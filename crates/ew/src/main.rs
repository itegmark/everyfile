//! `ew`: Everyfile from the terminal. It uses the same index file as the app.

use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use everyfile_core::config::Config;
use everyfile_core::scan::{Progress, ScanOptions};
use everyfile_core::{
    Meta, Query, SearchOptions, Snapshot, Sort, SortKey, scan_and_build, search, store,
};

const USAGE: &str = "\
ew: instant file search (the command-line side of Everyfile)

Usage:
  ew [find] [options] [QUERY...]   print matching paths (all entries if no query)
  ew scan [options]                rebuild the index and print timings
  ew bench [options] [QUERY...]    time searches over the saved index
  ew config                        print the config file path and the default config

Options:
  -c, --case            match case
  -p, --path            match terms against full paths
  -r, --regex           the query is one regular expression
  -s, --sort KEY        name (default), path, size or date
      --desc            reverse the order
  -n, --limit N         print at most N results
      --count           print only the number of results
  -0, --print0          separate results with NUL instead of newline
      --root DIR        index DIR instead of the configured roots (repeatable)
      --rescan          rebuild the index before searching
      --no-meta         skip sizes and dates (scan only)
  -j, --threads N       scan threads (default: one per CPU)
  -h, --help            show this help

Query syntax: words are ANDed; a|b is OR; !word excludes; \"two words\" is literal;
a word with / matches the full path; * and ? are wildcards. Modifiers: case: path:
regex: wfn: file: folder: ext:rs;toml size:>10mb size:1k..2m.";

struct Args {
    cmd: String,
    query: Vec<String>,
    opts: SearchOptions,
    sort: Sort,
    limit: Option<usize>,
    count: bool,
    print0: bool,
    roots: Vec<PathBuf>,
    rescan: bool,
    meta: bool,
    threads: Option<usize>,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        cmd: "find".into(),
        query: Vec::new(),
        opts: SearchOptions::default(),
        sort: Sort::default(),
        limit: None,
        count: false,
        print0: false,
        roots: Vec::new(),
        rescan: false,
        meta: true,
        threads: None,
    };
    let mut it = std::env::args().skip(1).peekable();
    if let Some(first) = it.peek()
        && ["find", "scan", "bench", "config"].contains(&first.as_str())
    {
        a.cmd = it.next().unwrap();
    }
    let mut only_query = false;
    while let Some(arg) = it.next() {
        if only_query || !arg.starts_with('-') || arg == "-" {
            a.query.push(arg);
            continue;
        }
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--" => only_query = true,
            "-c" | "--case" => a.opts.match_case = true,
            "-p" | "--path" => a.opts.match_path = true,
            "-r" | "--regex" => a.opts.regex = true,
            "-s" | "--sort" => {
                a.sort.key = match value("--sort")?.as_str() {
                    "name" => SortKey::Name,
                    "path" => SortKey::Path,
                    "size" => SortKey::Size,
                    "date" | "mtime" | "modified" => SortKey::Modified,
                    other => return Err(format!("unknown sort key '{other}'")),
                }
            }
            "--desc" => a.sort.descending = true,
            "-n" | "--limit" => {
                a.limit = Some(
                    value("--limit")?
                        .parse()
                        .map_err(|_| "--limit needs a number")?,
                )
            }
            "--count" => a.count = true,
            "-0" | "--print0" => a.print0 = true,
            "--root" => a.roots.push(PathBuf::from(value("--root")?)),
            "--rescan" => a.rescan = true,
            "--no-meta" => a.meta = false,
            "-j" | "--threads" => {
                a.threads = Some(
                    value("--threads")?
                        .parse()
                        .map_err(|_| "--threads needs a number")?,
                )
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other => return Err(format!("unknown option '{other}' (see ew --help)")),
        }
    }
    Ok(a)
}

fn scan_options(args: &Args, config: &Config) -> ScanOptions {
    let mut opts = config.scan_options();
    if !args.roots.is_empty() {
        opts.roots = args.roots.clone();
    }
    if let Some(t) = args.threads {
        opts.threads = t;
    }
    opts
}

/// The index file: the app's for the configured roots, a separate one for `--root`.
fn index_path(args: &Args) -> PathBuf {
    let path = store::default_path();
    if args.roots.is_empty() {
        path
    } else {
        path.with_file_name("index-ew-roots.bin")
    }
}

fn rebuild(opts: &ScanOptions, with_meta: bool, verbose: bool) -> io::Result<Snapshot> {
    let total = Instant::now();
    let (mut snap, stats, build) = scan_and_build(opts, &Progress::default())?;
    let mut meta_time = Duration::ZERO;
    if with_meta {
        let t = Instant::now();
        snap.meta = Meta::collect(&snap.index, &AtomicBool::new(false)).map(Arc::new);
        meta_time = t.elapsed();
    }
    if verbose {
        let ix = &snap.index;
        eprintln!(
            "{} entries ({} folders), {} unreadable folders",
            ix.len(),
            ix.dir_count(),
            stats.errors
        );
        eprintln!("  walk   {:>8.1} ms", ms(stats.walk));
        eprintln!("  merge  {:>8.1} ms", ms(stats.merge));
        eprintln!("  build  {:>8.1} ms", ms(build));
        if with_meta {
            eprintln!("  stat   {:>8.1} ms", ms(meta_time));
        }
        eprintln!("  total  {:>8.1} ms", ms(total.elapsed()));
        let mem = ix.memory_bytes() + snap.meta.as_ref().map_or(0, |m| m.memory_bytes());
        eprintln!("  memory {:>8.1} MiB", mem as f64 / (1 << 20) as f64);
    }
    Ok(snap)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn load_or_scan(args: &Args, config: &Config) -> io::Result<Snapshot> {
    let opts = scan_options(args, config);
    let key = opts.cache_key();
    let path = index_path(args);
    if !args.rescan
        && let Ok(snap) = store::load(&path, &key)
    {
        return Ok(snap);
    }
    let snap = rebuild(&opts, args.meta, false)?;
    store::save_quietly(&path, &snap, &key);
    Ok(snap)
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    let config = Config::load()?;
    match args.cmd.as_str() {
        "config" => {
            println!("# {}", Config::path().display());
            print!("{}", Config::default_file());
            Ok(())
        }
        "scan" => {
            let opts = scan_options(&args, &config);
            let snap = rebuild(&opts, args.meta, true).map_err(|e| e.to_string())?;
            let path = index_path(&args);
            store::save(&path, &snap, &opts.cache_key()).map_err(|e| e.to_string())?;
            eprintln!("saved to {}", path.display());
            Ok(())
        }
        "bench" => {
            let t = Instant::now();
            let snap = load_or_scan(&args, &config).map_err(|e| e.to_string())?;
            eprintln!(
                "index: {} entries, ready in {:.1} ms",
                snap.index.len(),
                ms(t.elapsed())
            );
            let queries = if args.query.is_empty() {
                vec![
                    "a".into(),
                    "readme".into(),
                    "*.rs".into(),
                    "ext:jpg;png".into(),
                    "lib !test".into(),
                    "/src/ main".into(),
                    "zzzqqq".into(),
                ]
            } else {
                args.query.clone()
            };
            for q in &queries {
                let mut times = Vec::new();
                let mut count = 0;
                for _ in 0..15 {
                    let t = Instant::now();
                    let query = Query::parse(q, args.opts)?;
                    let ids = search(
                        &snap.index,
                        snap.meta.as_deref(),
                        &query,
                        args.sort,
                        &AtomicBool::new(false),
                    )
                    .map_err(|_| "cancelled")?;
                    times.push(t.elapsed());
                    count = ids.len();
                }
                times.sort();
                println!(
                    "{:<16} {:>9} results   median {:>7.2} ms   best {:>7.2} ms",
                    q,
                    count,
                    ms(times[times.len() / 2]),
                    ms(times[0])
                );
            }
            Ok(())
        }
        _ => {
            let snap = load_or_scan(&args, &config).map_err(|e| e.to_string())?;
            let query = Query::parse(&args.query.join(" "), args.opts)?;
            let ids = search(
                &snap.index,
                snap.meta.as_deref(),
                &query,
                args.sort,
                &AtomicBool::new(false),
            )
            .map_err(|_| "cancelled")?;
            let ids = &ids[..args.limit.map_or(ids.len(), |l| l.min(ids.len()))];
            let stdout = io::stdout().lock();
            let mut out = BufWriter::with_capacity(1 << 16, stdout);
            let result: io::Result<()> = (|| {
                if args.count {
                    writeln!(out, "{}", ids.len())?;
                } else {
                    let sep = if args.print0 { b'\0' } else { b'\n' };
                    let mut buf = Vec::new();
                    for &id in ids {
                        snap.index.full_path_into(id, &mut buf);
                        buf.push(sep);
                        out.write_all(&buf)?;
                    }
                }
                out.flush()
            })();
            match result {
                Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(e.to_string()),
                _ => Ok(()),
            }
        }
    }
}

fn main() -> ExitCode {
    everyfile_core::config::adopt_earlier_name();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ew: {e}");
            ExitCode::FAILURE
        }
    }
}
