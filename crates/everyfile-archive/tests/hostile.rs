//! Extraction of hostile archives (TRD TEST-10, OPS-21): absolute paths, `..`, a link
//! followed by a file through it, hard links out of the tree, device entries, an entry
//! larger than declared, and zip bombs. Every archive is built here, in temporary folders.

mod common;

use std::fs;
use std::io::{Cursor, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use common::*;
use everyfile_archive::{
    Conflict, Error, ExtractOptions, Limits, Summary, extract, extract_to_new_folder,
    top_level_folder,
};

struct Setup {
    _t: tempfile::TempDir,
    base: PathBuf,
    target: PathBuf,
    outside: PathBuf,
}

fn setup() -> Setup {
    let t = tempfile::tempdir().unwrap();
    let base = t.path().to_path_buf();
    let target = base.join("target");
    let outside = base.join("outside");
    fs::create_dir(&target).unwrap();
    fs::create_dir(&outside).unwrap();
    Setup {
        _t: t,
        base,
        target,
        outside,
    }
}

fn write(path: &Path, bytes: &[u8]) -> PathBuf {
    fs::write(path, bytes).unwrap();
    path.to_path_buf()
}

fn run(archive: &Path, target: &Path) -> Result<Summary, Error> {
    extract(
        archive,
        target,
        &ExtractOptions::default(),
        &mut never_asked(),
        &mut no_progress(),
    )
}

fn run_with(archive: &Path, target: &Path, opts: &ExtractOptions) -> Result<Summary, Error> {
    extract(
        archive,
        target,
        opts,
        &mut never_asked(),
        &mut no_progress(),
    )
}

fn skipped_with(s: &Summary, entry: &str, needle: &str) -> bool {
    s.skipped
        .iter()
        .any(|n| n.path == Path::new(entry) && n.message.contains(needle))
}

fn zip_bytes(build: impl FnOnce(&mut zip::ZipWriter<Cursor<Vec<u8>>>)) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    build(&mut w);
    w.finish().unwrap().into_inner()
}

fn opts() -> zip::write::SimpleFileOptions {
    zip::write::SimpleFileOptions::default()
}

#[test]
fn absolute_and_dotdot_paths_stay_out() {
    let s = setup();
    let abs = s.outside.join("abs.txt");
    let tar = RawTar::new()
        .file(abs.to_str().unwrap().as_bytes(), b"absolute")
        .file(b"../escape.txt", b"up")
        .file(b"a/../../escape2.txt", b"up2")
        .file(b"./ok/../../escape3.txt", b"up3")
        .file(b"./fine.txt", b"fine")
        .finish();
    let archive = write(&s.base.join("evil.tar"), &tar);
    let sum = run(&archive, &s.target).unwrap();
    assert_eq!(fs::read(s.target.join("fine.txt")).unwrap(), b"fine");
    assert!(!abs.exists());
    for e in ["escape.txt", "escape2.txt", "escape3.txt"] {
        assert!(!s.base.join(e).exists(), "{e} escaped");
    }
    assert_eq!(list(&s.target), vec![PathBuf::from("fine.txt")]);
    assert!(skipped_with(&sum, abs.to_str().unwrap(), "absolute"));
    assert!(skipped_with(&sum, "../escape.txt", ".."));
    assert_eq!(sum.skipped.len(), 4);
    assert_eq!(sum.entries, 1);

    // The same in a zip.
    let z = zip_bytes(|w| {
        w.start_file(abs.to_str().unwrap(), opts()).unwrap();
        w.write_all(b"absolute").unwrap();
        w.start_file("../zescape.txt", opts()).unwrap();
        w.write_all(b"up").unwrap();
        w.start_file("zfine.txt", opts()).unwrap();
        w.write_all(b"fine").unwrap();
    });
    let archive = write(&s.base.join("evil.zip"), &z);
    let sum = run(&archive, &s.target).unwrap();
    assert!(!abs.exists());
    assert!(!s.base.join("zescape.txt").exists());
    assert_eq!(fs::read(s.target.join("zfine.txt")).unwrap(), b"fine");
    assert_eq!(sum.skipped.len(), 2, "{:?}", sum.skipped);
}

#[test]
fn link_then_file_through_it() {
    let s = setup();
    let tar = RawTar::new()
        .symlink(b"a", s.outside.to_str().unwrap().as_bytes())
        .file(b"a/x", b"through absolute link")
        .symlink(b"b", b"../outside")
        .file(b"b/y", b"through relative link")
        .dir(b"real")
        .symlink(b"c", b"real")
        .file(b"c/z", b"through a link that stays inside")
        .symlink(b"real/up", b"../..")
        .file(b"real/up/outside/w", b"through a nested link")
        .finish();
    let archive = write(&s.base.join("links.tar"), &tar);
    let sum = run(&archive, &s.target).unwrap();
    assert_eq!(
        fs::read_dir(&s.outside).unwrap().count(),
        0,
        "wrote outside"
    );
    assert!(
        fs::symlink_metadata(s.target.join("a"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(!s.target.join("real/z").exists());
    for e in ["a/x", "b/y", "c/z", "real/up/outside/w"] {
        assert!(
            skipped_with(&sum, e, "symbolic link"),
            "{e}: {:?}",
            sum.skipped
        );
    }
    // Links themselves are created, untouched.
    assert_eq!(
        fs::read_link(s.target.join("b")).unwrap(),
        Path::new("../outside")
    );

    // A link the user already had in the target is not followed either.
    let s = setup();
    std::os::unix::fs::symlink(&s.outside, s.target.join("mine")).unwrap();
    let tar = RawTar::new().file(b"mine/x", b"no").finish();
    let archive = write(&s.base.join("pre.tar"), &tar);
    let sum = run(&archive, &s.target).unwrap();
    assert_eq!(fs::read_dir(&s.outside).unwrap().count(), 0);
    assert!(skipped_with(&sum, "mine/x", "symbolic link"));

    // And in a zip.
    let s = setup();
    let z = zip_bytes(|w| {
        w.add_symlink("l", s.outside.to_str().unwrap(), opts())
            .unwrap();
        w.start_file("l/x", opts()).unwrap();
        w.write_all(b"no").unwrap();
    });
    let archive = write(&s.base.join("links.zip"), &z);
    let sum = run(&archive, &s.target).unwrap();
    assert_eq!(fs::read_dir(&s.outside).unwrap().count(), 0);
    assert!(skipped_with(&sum, "l/x", "symbolic link"));
    assert_eq!(fs::read_link(s.target.join("l")).unwrap(), s.outside);
}

#[test]
fn a_folder_entry_over_a_link_is_a_conflict_not_a_path() {
    let s = setup();
    let tar = RawTar::new()
        .symlink(b"d", s.outside.to_str().unwrap().as_bytes())
        .dir(b"d")
        .file(b"d/x", b"x")
        .finish();
    let archive = write(&s.base.join("d.tar"), &tar);
    // Skip: the folder and its contents are skipped.
    let sum = extract(
        &archive,
        &s.target,
        &ExtractOptions::default(),
        &mut answer(Conflict::Skip),
        &mut no_progress(),
    )
    .unwrap();
    assert_eq!(fs::read_dir(&s.outside).unwrap().count(), 0);
    assert!(skipped_with(&sum, "d/x", "skipped"));
    // Replace: a file never replaces a folder or the reverse; the folder gets a new name
    // and its contents follow it.
    let t2 = s.base.join("t2");
    fs::create_dir(&t2).unwrap();
    let sum = extract(
        &archive,
        &t2,
        &ExtractOptions::default(),
        &mut answer(Conflict::Replace),
        &mut no_progress(),
    )
    .unwrap();
    assert_eq!(fs::read_dir(&s.outside).unwrap().count(), 0);
    assert_eq!(fs::read(t2.join("d (2)/x")).unwrap(), b"x");
    assert!(!sum.warnings.is_empty());
}

#[test]
fn hard_links_must_point_inside_to_extracted_files() {
    let s = setup();
    let secret = write(&s.outside.join("secret"), b"secret");
    write(&s.target.join("pre"), b"was here");
    let tar = RawTar::new()
        .file(b"f", b"data")
        .hardlink(b"h_ok", b"f")
        .hardlink(b"h_abs", secret.to_str().unwrap().as_bytes())
        .hardlink(b"h_up", b"../outside/secret")
        .hardlink(b"h_pre", b"pre")
        .symlink(b"s", secret.to_str().unwrap().as_bytes())
        .hardlink(b"h_sym", b"s")
        .hardlink(b"h_none", b"missing")
        .finish();
    let archive = write(&s.base.join("hard.tar"), &tar);
    let sum = run(&archive, &s.target).unwrap();
    let f = fs::metadata(s.target.join("f")).unwrap();
    let h = fs::metadata(s.target.join("h_ok")).unwrap();
    assert_eq!(f.ino(), h.ino());
    for e in ["h_abs", "h_up", "h_pre", "h_sym", "h_none"] {
        assert!(!s.target.join(e).exists(), "{e} was created");
        assert!(sum.skipped.iter().any(|n| n.path == Path::new(e)), "{e}");
    }
    assert!(skipped_with(&sum, "h_up", "outside"));
    assert!(skipped_with(
        &sum,
        "h_pre",
        "not extracted from this archive"
    ));
    assert_eq!(fs::metadata(&secret).unwrap().nlink(), 1);
    assert_eq!(fs::read(s.target.join("pre")).unwrap(), b"was here");
}

#[test]
fn devices_and_fifos_are_not_created() {
    let s = setup();
    let tar = RawTar::new()
        .raw(b"chr", b'3', 0, b"", b"", 0o666)
        .raw(b"blk", b'4', 0, b"", b"", 0o666)
        .raw(b"fifo", b'6', 0, b"", b"", 0o666)
        .file(b"plain", b"ok")
        .finish();
    let archive = write(&s.base.join("dev.tar"), &tar);
    let sum = run(&archive, &s.target).unwrap();
    assert_eq!(list(&s.target), vec![PathBuf::from("plain")]);
    assert!(skipped_with(&sum, "chr", "device"));
    assert!(skipped_with(&sum, "blk", "device"));
    assert!(skipped_with(&sum, "fifo", "FIFO"));

    // A zip entry whose Unix mode says FIFO or device.
    let z = zip_bytes(|w| {
        let o = opts()
            .system(zip::System::Unix)
            .external_attributes(0o010_644 << 16);
        w.start_file("zfifo", o).unwrap();
        let o = opts()
            .system(zip::System::Unix)
            .external_attributes(0o020_644 << 16);
        w.start_file("zchr", o).unwrap();
    });
    let archive = write(&s.base.join("dev.zip"), &z);
    let sum = run(&archive, &s.target).unwrap();
    assert!(!s.target.join("zfifo").exists());
    assert!(!s.target.join("zchr").exists());
    assert!(skipped_with(&sum, "zfifo", "FIFO"));
    assert!(skipped_with(&sum, "zchr", "device"));
}

#[test]
fn setuid_setgid_and_owners_are_dropped() {
    let s = setup();
    let tar = RawTar::new()
        .file_mode(b"suid", b"#!/bin/sh\n", 0o4755)
        .file_mode(b"sgid", b"x", 0o2750)
        .raw(b"sdir", b'5', 0, b"", b"", 0o3775)
        .finish();
    let archive = write(&s.base.join("suid.tar"), &tar);
    let sum = run(&archive, &s.target).unwrap();
    let mode = |n: &str| fs::metadata(s.target.join(n)).unwrap().permissions().mode() & 0o7777;
    let m = !umask() & 0o777;
    assert_eq!(mode("suid"), 0o755 & m);
    assert_eq!(mode("sgid"), 0o750 & m);
    assert_eq!(mode("sdir"), 0o775 & m);
    let me = rustix_uid();
    assert_eq!(fs::metadata(s.target.join("suid")).unwrap().uid(), me);
    assert!(sum.warnings.iter().any(|n| n.message.contains("setuid")));
}

fn rustix_uid() -> u32 {
    fs::metadata("/proc/self").unwrap().uid()
}

/// Rewrites a stored zip entry's declared uncompressed size in both headers.
fn patch_zip_size(z: &mut [u8], index: usize, size: u32) {
    let ar = zip::ZipArchive::new(Cursor::new(z.to_vec())).unwrap();
    let d = ar.by_index_data(index).unwrap();
    let local = d.header_start() as usize;
    let central = d.central_header_start() as usize;
    z[local + 22..local + 26].copy_from_slice(&size.to_le_bytes());
    z[central + 24..central + 28].copy_from_slice(&size.to_le_bytes());
}

#[test]
fn an_entry_larger_than_declared_stops_extraction() {
    let s = setup();
    let big = vec![b'A'; 100_000];
    let mut z = zip_bytes(|w| {
        w.start_file("first.txt", opts()).unwrap();
        w.write_all(b"fine").unwrap();
        w.start_file("liar.bin", opts()).unwrap();
        w.write_all(&big).unwrap();
    });
    patch_zip_size(&mut z, 1, 10);
    let archive = write(&s.base.join("liar.zip"), &z);
    let e = run(&archive, &s.target).unwrap_err();
    assert!(
        matches!(&e, Error::EntryTooLarge { entry, declared: 10 } if entry == Path::new("liar.bin")),
        "{e:?}"
    );
    assert!(!s.target.join("liar.bin").exists());
    assert!(!has_temp(&s.target));

    // In a tar the extra bytes run into where the next header should be.
    let s = setup();
    let tar = RawTar::new()
        .raw(b"liar.txt", b'0', 10, &[b'B'; 2000], b"", 0o644)
        .file(b"after", b"x")
        .finish();
    let archive = write(&s.base.join("liar.tar"), &tar);
    let e = extract_to_new_folder(
        &archive,
        &s.target,
        "out".as_ref(),
        &ExtractOptions::default(),
        &mut never_asked(),
        &mut no_progress(),
    )
    .unwrap_err();
    assert!(matches!(e, Error::Malformed(_)), "{e:?}");
    // Extract to "name/" leaves nothing behind.
    assert_eq!(list(&s.target), Vec::<PathBuf>::new());
}

#[test]
fn zip_bomb_is_refused_before_writing() {
    let s = setup();
    let mb = vec![0u8; 1 << 20];
    let z = zip_bytes(|w| {
        for i in 0..100 {
            w.start_file(format!("zeros{i}"), opts()).unwrap();
            w.write_all(&mb).unwrap();
        }
    });
    assert!(z.len() < 1 << 20, "the bomb should be small: {}", z.len());
    let archive = write(&s.base.join("bomb.zip"), &z);
    let e = run(&archive, &s.target).unwrap_err();
    assert!(matches!(e, Error::LimitExceeded(_)), "{e:?}");
    assert_eq!(list(&s.target), Vec::<PathBuf>::new());

    // A bigger explicit limit lets it through.
    let opts = ExtractOptions {
        limits: Limits {
            max_output_bytes: Some(200 << 20),
            ..Limits::default()
        },
    };
    let sum = run_with(&archive, &s.target, &opts).unwrap();
    assert_eq!(sum.entries, 100);
}

#[test]
fn compressed_tar_bomb_stops_while_writing() {
    let s = setup();
    let mut b = tar::Builder::new(Vec::new());
    let mb = vec![0u8; 1 << 20];
    for i in 0..40 {
        let mut h = tar::Header::new_gnu();
        h.set_size(mb.len() as u64);
        h.set_mode(0o644);
        b.append_data(&mut h, format!("zeros{i}"), &mb[..]).unwrap();
    }
    let tar = b.into_inner().unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    gz.write_all(&tar).unwrap();
    let archive = write(&s.base.join("bomb.tar.gz"), &gz.finish().unwrap());
    let opts = ExtractOptions {
        limits: Limits {
            max_ratio: 100,
            min_output_bytes: 4 << 20,
            ..Limits::default()
        },
    };
    let e = run_with(&archive, &s.target, &opts).unwrap_err();
    assert!(matches!(e, Error::LimitExceeded(_)), "{e:?}");
    let written: u64 = list(&s.target)
        .iter()
        .map(|p| fs::metadata(s.target.join(p)).unwrap().len())
        .sum();
    assert!(written <= 4 << 20, "{written}");
    assert!(!has_temp(&s.target));
}

#[test]
fn entry_count_limit() {
    let s = setup();
    let mut t = RawTar::new();
    for i in 0..20 {
        t.file(format!("f{i}").as_bytes(), b"");
    }
    let archive = write(&s.base.join("many.tar"), &t.finish());
    let opts = ExtractOptions {
        limits: Limits {
            max_entries: 10,
            ..Limits::default()
        },
    };
    let e = run_with(&archive, &s.target, &opts).unwrap_err();
    assert!(matches!(e, Error::LimitExceeded(_)), "{e:?}");
    let z = zip_bytes(|w| {
        for i in 0..20 {
            w.start_file(format!("z{i}"), opts_z()).unwrap();
        }
    });
    let archive = write(&s.base.join("many.zip"), &z);
    let e = run_with(&archive, &s.target, &opts).unwrap_err();
    assert!(matches!(e, Error::LimitExceeded(_)), "{e:?}");
    assert!(!s.target.join("z0").exists());
}

fn opts_z() -> zip::write::SimpleFileOptions {
    opts()
}

#[test]
fn conflicts_are_asked_and_never_silent() {
    let s = setup();
    let tar = RawTar::new().file(b"same.txt", b"new").finish();
    let archive = write(&s.base.join("c.tar"), &tar);
    let existing = write(&s.target.join("same.txt"), b"old");
    let ex = |c: Conflict| {
        let mut asked = Vec::new();
        let r = extract(
            &archive,
            &s.target,
            &ExtractOptions::default(),
            &mut |p: &Path| {
                asked.push(p.to_path_buf());
                c
            },
            &mut no_progress(),
        );
        (r, asked)
    };
    let (r, asked) = ex(Conflict::Skip);
    assert_eq!(asked, vec![existing.clone()]);
    assert!(skipped_with(&r.unwrap(), "same.txt", "exists"));
    assert_eq!(fs::read(&existing).unwrap(), b"old");

    let (r, _) = ex(Conflict::KeepBoth);
    r.unwrap();
    assert_eq!(fs::read(&existing).unwrap(), b"old");
    assert_eq!(fs::read(s.target.join("same (2).txt")).unwrap(), b"new");

    let (r, _) = ex(Conflict::Cancel);
    assert!(matches!(r, Err(Error::Cancelled)));

    let (r, _) = ex(Conflict::Replace);
    r.unwrap();
    assert_eq!(fs::read(&existing).unwrap(), b"new");
    assert!(!has_temp(&s.target));

    // Duplicate members of one archive replace each other without asking, as in tar.
    let s = setup();
    let tar = RawTar::new()
        .file(b"dup", b"one")
        .file(b"dup", b"two")
        .finish();
    let archive = write(&s.base.join("dup.tar"), &tar);
    run(&archive, &s.target).unwrap();
    assert_eq!(fs::read(s.target.join("dup")).unwrap(), b"two");
}

#[test]
fn cancel_removes_the_partial_file() {
    let s = setup();
    let data = vec![7u8; 4 << 20];
    let tar = RawTar::new().file(b"big", &data).finish();
    let archive = write(&s.base.join("big.tar"), &tar);
    let mut calls = 0;
    let e = extract(
        &archive,
        &s.target,
        &ExtractOptions::default(),
        &mut never_asked(),
        &mut |p| {
            calls += 1;
            if p.written > 0 {
                Err(everyfile_archive::Cancelled)
            } else {
                Ok(())
            }
        },
    )
    .unwrap_err();
    assert!(matches!(e, Error::Cancelled));
    assert_eq!(list(&s.target), Vec::<PathBuf>::new());
    assert!(calls >= 2);
}

#[test]
fn zip_names_without_utf8_flag_are_cp437() {
    let s = setup();
    let mut z = zip_bytes(|w| {
        w.start_file("X.txt", opts()).unwrap();
        w.write_all(b"cp437").unwrap();
    });
    // 0x81 is "ü" in CP437; ASCII names carry no UTF-8 flag.
    let ar = zip::ZipArchive::new(Cursor::new(z.clone())).unwrap();
    let d = ar.by_index_data(0).unwrap();
    let (local, central) = (
        d.header_start() as usize + 30,
        d.central_header_start() as usize + 46,
    );
    z[local] = 0x81;
    z[central] = 0x81;
    let archive = write(&s.base.join("cp437.zip"), &z);
    run(&archive, &s.target).unwrap();
    assert_eq!(fs::read(s.target.join("ü.txt")).unwrap(), b"cp437");
}

#[test]
fn top_level_folder_detection() {
    let s = setup();
    let one = RawTar::new()
        .dir(b"top/")
        .file(b"top/a", b"")
        .file(b"./top/b/c", b"")
        .file(b"../ignored", b"")
        .finish();
    let spill = RawTar::new()
        .file(b"top/a", b"")
        .file(b"loose", b"")
        .finish();
    let two = RawTar::new()
        .file(b"one/a", b"")
        .file(b"two/a", b"")
        .finish();
    let p = |n: &str, b: &[u8]| write(&s.base.join(n), b);
    let mut np = no_progress();
    assert_eq!(
        top_level_folder(&p("1.tar", &one), &mut np).unwrap(),
        Some("top".into())
    );
    assert_eq!(
        top_level_folder(&p("2.tar", &spill), &mut np).unwrap(),
        None
    );
    assert_eq!(top_level_folder(&p("3.tar", &two), &mut np).unwrap(), None);
    let z = zip_bytes(|w| {
        w.add_directory("pkg/", opts()).unwrap();
        w.start_file("pkg/readme", opts()).unwrap();
    });
    assert_eq!(
        top_level_folder(&p("4.zip", &z), &mut np).unwrap(),
        Some("pkg".into())
    );
}

#[test]
fn new_folder_name_conflict_keeps_both() {
    let s = setup();
    let tar = RawTar::new().file(b"x", b"1").finish();
    let archive = write(&s.base.join("n.tar"), &tar);
    fs::create_dir(s.target.join("n")).unwrap();
    let sum = extract_to_new_folder(
        &archive,
        &s.target,
        "n".as_ref(),
        &ExtractOptions::default(),
        &mut answer(Conflict::KeepBoth),
        &mut no_progress(),
    )
    .unwrap();
    assert_eq!(sum.output, Some(s.target.join("n (2)")));
    assert_eq!(fs::read(s.target.join("n (2)/x")).unwrap(), b"1");
    let sum = extract_to_new_folder(
        &archive,
        &s.target,
        "n".as_ref(),
        &ExtractOptions::default(),
        &mut answer(Conflict::Skip),
        &mut no_progress(),
    )
    .unwrap();
    assert_eq!(sum.output, None);
    assert!(!has_temp(&s.target));
    assert_eq!(fs::read_dir(&s.target).unwrap().count(), 2);
}

#[test]
fn garbage_is_an_error_not_a_panic() {
    let s = setup();
    for (name, bytes) in [
        ("g.zip", &b"PK\x03\x04garbage"[..]),
        ("g.tar.gz", &[0x1f, 0x8b, 8, 0, 1, 2, 3][..]),
        ("g.tar.xz", &[0xfd, b'7', b'z', b'X', b'Z', 0, 9, 9][..]),
        ("g.tar.zst", &[0x28, 0xb5, 0x2f, 0xfd, 1, 2][..]),
        ("g.tar.bz2", &b"BZh91AY&SYgarbage"[..]),
        ("g.tar", &[b'x'; 1024][..]),
        ("g.txt", &b"hello"[..]),
    ] {
        let archive = write(&s.base.join(name), bytes);
        let r = run(&archive, &s.target);
        assert!(
            r.is_err() || r.as_ref().unwrap().entries == 0,
            "{name}: {r:?}"
        );
        let _ = top_level_folder(&archive, &mut no_progress());
    }
    assert_eq!(list(&s.target), Vec::<PathBuf>::new());
}
