use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use everyfile_core::scan::{self, Progress, RawRoot, RawTree, ScanOptions};
use everyfile_core::{
    Index, Kind, Meta, NONE, Query, SearchOptions, Snapshot, Sort, SortKey, search, store,
};

fn tree(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&root);
    for d in ["a/b", "Ä", "skipme/deep"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    for (f, len) in [
        ("README.md", 10),
        ("a/readme.txt", 1),
        ("a/b/Main.rs", 100),
        ("a/b/lib.rs", 200),
        ("a/b/.hidden", 0),
        ("Ä/Ünïcode.TXT", 5),
        ("empty.bin", 0),
        ("a/two.bin", 2048),
        ("skipme/deep/invisible.txt", 1),
    ] {
        fs::write(root.join(f), vec![b'x'; len]).unwrap();
    }
    std::os::unix::fs::symlink("a", root.join("link")).unwrap();
    root
}

fn snapshot(root: &Path) -> Snapshot {
    let opts = ScanOptions {
        roots: vec![root.to_path_buf()],
        exclude: vec![root.join("skipme")],
        skip_special_mounts: true,
        threads: 4,
        low_priority: false,
    };
    let (raw, stats) = scan::scan(&opts, &Progress::default()).unwrap();
    assert_eq!(stats.errors, 0);
    let index = Index::build(raw);
    let meta = Meta::collect(&index, &AtomicBool::new(false)).unwrap();
    Snapshot {
        index: Arc::new(index),
        meta: Some(Arc::new(meta)),
        scanned_at: SystemTime::now(),
    }
}

fn find(snap: &Snapshot, root: &Path, q: &str) -> Vec<String> {
    find_sorted(snap, root, q, Sort::default())
}

fn find_sorted(snap: &Snapshot, root: &Path, q: &str, sort: Sort) -> Vec<String> {
    let query = Query::parse(q, SearchOptions::default()).unwrap();
    let ids = search(
        &snap.index,
        snap.meta.as_deref(),
        &query,
        sort,
        &AtomicBool::new(false),
    )
    .unwrap();
    ids.iter()
        .map(|&id| {
            let p = snap.index.full_path(id);
            p.strip_prefix(root).unwrap().to_string_lossy().into_owned()
        })
        .collect()
}

fn set(v: &[&str]) -> BTreeSet<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn as_set(v: Vec<String>) -> BTreeSet<String> {
    v.into_iter().collect()
}

#[test]
fn scans_and_searches_a_real_tree() {
    let root = tree("e2e-search");
    let snap = snapshot(&root);
    let ix = &snap.index;
    // root + a, a/b, Ä, skipme (listed, not entered) + 8 files + link
    assert_eq!(ix.len(), 1 + 4 + 8 + 1);

    assert_eq!(
        as_set(find(&snap, &root, "readme")),
        set(&["README.md", "a/readme.txt"])
    );
    assert_eq!(find(&snap, &root, "case:README"), vec!["README.md"]);
    assert_eq!(
        as_set(find(&snap, &root, "*.rs")),
        set(&["a/b/Main.rs", "a/b/lib.rs"])
    );
    assert_eq!(
        as_set(find(&snap, &root, "ext:rs")),
        set(&["a/b/Main.rs", "a/b/lib.rs"])
    );
    assert_eq!(find(&snap, &root, "/b/ main"), vec!["a/b/Main.rs"]);
    assert_eq!(find(&snap, &root, "ünïcode"), vec!["Ä/Ünïcode.TXT"]);
    assert_eq!(find(&snap, &root, "ä"), vec!["Ä"]);
    assert_eq!(find(&snap, &root, "rs !lib"), vec!["a/b/Main.rs"]);
    assert_eq!(
        as_set(find(&snap, &root, "readme | lib")),
        set(&["README.md", "a/readme.txt", "a/b/lib.rs"])
    );
    assert_eq!(find(&snap, &root, "regex:^m.*s$"), vec!["a/b/Main.rs"]);
    assert_eq!(find(&snap, &root, "wfn:lib.rs"), vec!["a/b/lib.rs"]);
    assert!(find(&snap, &root, "wfn:lib").is_empty());
    assert!(
        find(&snap, &root, "invisible").is_empty(),
        "excluded folder is not entered"
    );
    assert_eq!(
        as_set(find(&snap, &root, "folder:")),
        set(&["", "a", "a/b", "Ä", "skipme"])
    );
    assert_eq!(
        as_set(find(&snap, &root, "size:>1k")),
        set(&["", "a", "a/two.bin"]),
        "folder sizes are totals"
    );
    assert_eq!(find(&snap, &root, "link"), vec!["link"]);
    let link = ix
        .by_name()
        .iter()
        .copied()
        .find(|&id| ix.name(id) == b"link")
        .unwrap();
    assert_eq!(ix.kind(link), Kind::Symlink);

    let meta = snap.meta.as_ref().unwrap();
    let total: u64 = 10 + 1 + 100 + 200 + 5 + 2048;
    let root_id = ix.roots()[0].id;
    assert_eq!(meta.size(root_id), total + symlink_size(&root.join("link")));

    // Orderings.
    let by_size = find_sorted(
        &snap,
        &root,
        "file: !link",
        Sort {
            key: SortKey::Size,
            descending: true,
        },
    );
    assert_eq!(by_size[0], "a/two.bin");
    let by_path = find_sorted(
        &snap,
        &root,
        "",
        Sort {
            key: SortKey::Path,
            descending: false,
        },
    );
    assert_eq!(by_path[0], "", "the root comes first in path order");
    let pos = |p: &str| by_path.iter().position(|x| x == p).unwrap();
    assert!(
        pos("a") < pos("a/b")
            && pos("a/b") < pos("a/b/Main.rs")
            && pos("a/two.bin") < pos("empty.bin")
    );
    let names: Vec<String> = ix
        .by_name()
        .iter()
        .map(|&id| String::from_utf8_lossy(ix.name(id)).to_lowercase())
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "name order");
}

fn symlink_size(p: &Path) -> u64 {
    fs::symlink_metadata(p).unwrap().len()
}

#[test]
fn save_and_load_round_trip() {
    let root = tree("e2e-store");
    let snap = snapshot(&root);
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join("e2e-index.bin");
    store::save(&file, &snap, b"key-1").unwrap();
    let loaded = store::load(&file, b"key-1").unwrap();
    assert!(
        store::load(&file, b"key-2").is_err(),
        "other settings force a rescan"
    );
    for q in ["", "readme", "ext:rs", "/b/", "size:>1k", "folder:"] {
        assert_eq!(find(&snap, &root, q), find(&loaded, &root, q), "{q}");
    }
    let mut damaged = fs::read(&file).unwrap();
    let mid = damaged.len() / 2;
    damaged.truncate(mid);
    fs::write(&file, damaged).unwrap();
    assert!(store::load(&file, b"key-1").is_err());
}

/// A synthetic index far larger than one search chunk, checked against a naive scan.
#[test]
fn chunked_search_matches_naive_search() {
    let n = 100_000u32;
    let mut raw = RawTree {
        parent: vec![NONE],
        name_off: vec![0],
        kind: vec![Kind::Dir as u8],
        names: b"/\0".to_vec(),
        roots: vec![RawRoot {
            id: 0,
            path: b"/".to_vec(),
        }],
    };
    let mut seed = 0x2545F4914F6CDD1Du64;
    let mut rand = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut names = vec!["/".to_string()];
    for i in 1..n {
        let len = 1 + (rand() % 12) as usize;
        let name: String = (0..len)
            .map(|_| b"abcAB.x"[(rand() % 7) as usize] as char)
            .collect::<String>()
            + &i.to_string();
        // Every 100th entry is a directory; files hang off the nearest earlier directory.
        let parent = (i / 100) * 100;
        raw.parent.push(if parent == i { 0 } else { parent });
        raw.kind.push(if i % 100 == 0 {
            Kind::Dir as u8
        } else {
            Kind::File as u8
        });
        raw.name_off.push(raw.names.len() as u32);
        raw.names.extend_from_slice(name.as_bytes());
        raw.names.push(0);
        names.push(name);
    }
    raw.name_off.push(raw.names.len() as u32);
    let ix = Index::build(raw);
    for q in [
        "ab", "a", "BA.", "x9", "abcab", "zzz", "ab !x", "ab | 77", "case:AB",
    ] {
        let query = Query::parse(q, SearchOptions::default()).unwrap();
        let got: BTreeSet<u32> =
            search(&ix, None, &query, Sort::default(), &AtomicBool::new(false))
                .unwrap()
                .into_iter()
                .collect();
        let want: BTreeSet<u32> = (0..n)
            .filter(|&id| {
                let name = &names[id as usize];
                let l = name.to_lowercase();
                match q {
                    "ab !x" => l.contains("ab") && !l.contains('x'),
                    "ab | 77" => l.contains("ab") || l.contains("77"),
                    "case:AB" => name.contains("AB"),
                    q => l.contains(&q.to_lowercase()),
                }
            })
            .collect();
        assert_eq!(got, want, "query {q:?}");
    }
    let all = search(
        &ix,
        None,
        &Query::parse("", SearchOptions::default()).unwrap(),
        Sort::default(),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(all.len(), n as usize);
}

#[test]
fn subtree_scope_and_lookup() {
    use everyfile_core::{Scope, search_in};
    let root = tree("scope").canonicalize().unwrap();
    let snap = snapshot(&root);
    let ix = &snap.index;
    let rb = root.as_os_str().as_encoded_bytes();

    // Lookup finds every listed path and nothing else.
    let a = ix.lookup(&[rb, b"/a"].concat()).expect("a is indexed");
    assert!(ix.is_dir(a));
    assert_eq!(ix.full_path(a), root.join("a"));
    let main = ix.lookup(&[rb, b"/a/b/Main.rs"].concat()).unwrap();
    assert_eq!(ix.name(main), b"Main.rs");
    assert_eq!(
        ix.lookup(&[rb, b"/a/b/main.rs"].concat()),
        None,
        "case matters"
    );
    assert_eq!(
        ix.lookup(&[rb, b"/a/"].concat()),
        Some(a),
        "a trailing slash is fine"
    );
    assert_eq!(ix.lookup(&[rb, b"/nope"].concat()), None);
    assert_eq!(ix.lookup(rb).map(|id| ix.full_path(id)), Some(root.clone()));

    // A subtree's ranks cover exactly the entries below it.
    let r = ix.subtree_ranks(a);
    let mut below: Vec<String> = ix.by_path()[r.start as usize..r.end as usize]
        .iter()
        .map(|&id| {
            ix.full_path(id)
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    below.sort();
    assert_eq!(
        below,
        [
            "a",
            "a/b",
            "a/b/.hidden",
            "a/b/Main.rs",
            "a/b/lib.rs",
            "a/readme.txt",
            "a/two.bin"
        ]
    );

    let run = |q: &str, scope: &Scope| -> BTreeSet<String> {
        let query = Query::parse(q, SearchOptions::default()).unwrap();
        search_in(
            ix,
            snap.meta.as_deref(),
            &query,
            Sort::default(),
            scope,
            &AtomicBool::new(false),
        )
        .unwrap()
        .iter()
        .map(|&id| {
            ix.full_path(id)
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
    };
    let in_a = Scope {
        within: Some(r.clone()),
        exclude: vec![],
    };
    assert_eq!(run("readme", &in_a), set(&["a/readme.txt"]));
    assert_eq!(run("*.rs", &in_a), set(&["a/b/Main.rs", "a/b/lib.rs"]));
    assert_eq!(
        run("", &in_a).len(),
        7,
        "an empty query lists the whole subtree"
    );
    let b = ix.lookup(&[rb, b"/a/b"].concat()).unwrap();
    let not_b = Scope {
        within: None,
        exclude: vec![ix.subtree_ranks(b)],
    };
    assert_eq!(run("rs", &not_b), set(&[]));
    assert_eq!(run("readme", &not_b), set(&["README.md", "a/readme.txt"]));
}
