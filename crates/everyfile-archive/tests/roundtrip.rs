//! Compress then extract (TRD OPS-18): zip, tar.zst and tar.gz with nested and empty
//! folders, links, Unicode and non-UTF-8 names, permissions and times; plus reading the
//! other tar formats, format detection, and the never-clobber rule for new archives.

mod common;

use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use common::*;
use everyfile_archive::{
    CompressFormat, Error, ExtractOptions, Format, compress, default_archive_name, detect_format,
    extract, extract_to_new_folder, suggested_folder_name, top_level_folder,
};

const NON_UTF8: &[u8] = b"caf\xe9.txt";

/// A source tree with something of every kind.
fn make_tree(root: &Path, non_utf8: bool) {
    let set_mtime = |p: &Path, secs: u64| {
        let f = fs::File::options().write(true).open(p).unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    };
    fs::create_dir_all(root.join("nested/a/b")).unwrap();
    fs::write(root.join("nested/a/b/deep.txt"), b"deep inside").unwrap();
    set_mtime(&root.join("nested/a/b/deep.txt"), 1_600_000_000);
    fs::create_dir(root.join("empty")).unwrap();
    symlink("nested/a/b/deep.txt", root.join("link")).unwrap();
    symlink("/nonexistent/dangling", root.join("abs_link")).unwrap();
    symlink("../a", root.join("nested/a/b/up")).unwrap();
    fs::write(root.join("ünïcödé ✓.txt"), "unicode".as_bytes()).unwrap();
    fs::write(root.join("exec.sh"), b"#!/bin/sh\necho hi\n").unwrap();
    fs::set_permissions(root.join("exec.sh"), fs::Permissions::from_mode(0o750)).unwrap();
    fs::write(root.join("private.txt"), b"mine").unwrap();
    fs::set_permissions(root.join("private.txt"), fs::Permissions::from_mode(0o600)).unwrap();
    fs::create_dir(root.join("dir750")).unwrap();
    fs::write(root.join("dir750/in.txt"), b"in").unwrap();
    fs::set_permissions(root.join("dir750"), fs::Permissions::from_mode(0o750)).unwrap();
    // 3 MiB that does not compress away, to cross chunk boundaries.
    let mut x = 0x1234_5678u32;
    let big: Vec<u8> = (0..3 << 20)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect();
    fs::write(root.join("nested/big.bin"), &big).unwrap();
    fs::write(root.join("nested/zero-length"), b"").unwrap();
    // A name over 100 bytes needs a tar long-name record.
    let long = "l".repeat(150);
    fs::write(root.join("nested").join(&long), b"long name").unwrap();
    if non_utf8 {
        fs::write(root.join(OsStr::from_bytes(NON_UTF8)), b"latin-1 name").unwrap();
    }
}

fn round_trip(format: CompressFormat, non_utf8: bool) {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    make_tree(&src, non_utf8);
    let archive = t
        .path()
        .join(default_archive_name(std::slice::from_ref(&src), format));
    let mut calls = 0u32;
    let sum = compress(std::slice::from_ref(&src), &archive, format, &mut |p| {
        calls += 1;
        assert!(p.read <= p.total);
        Ok(())
    })
    .unwrap();
    assert!(calls > 0);
    assert_eq!(sum.output.as_deref(), Some(archive.as_path()));
    assert!(sum.skipped.is_empty(), "{:?}", sum.skipped);
    assert!(!has_temp(t.path()));
    let expected_format = match format {
        CompressFormat::Zip => Format::Zip,
        CompressFormat::TarZst => Format::TarZst,
        CompressFormat::TarGz => Format::TarGz,
    };
    assert_eq!(detect_format(&archive).unwrap(), expected_format);
    assert_eq!(
        top_level_folder(&archive, &mut no_progress()).unwrap(),
        Some("src".into())
    );

    let out = t.path().join("out");
    fs::create_dir(&out).unwrap();
    let name = suggested_folder_name(&archive);
    assert_eq!(name, "src");
    let sum = extract_to_new_folder(
        &archive,
        &out,
        &name,
        &ExtractOptions::default(),
        &mut never_asked(),
        &mut no_progress(),
    )
    .unwrap();
    assert!(sum.skipped.is_empty(), "{:?}", sum.skipped);
    let made = sum.output.unwrap();
    assert_eq!(made, out.join("src"));
    assert_same_tree(&src, &made.join("src"), true);
    assert!(!has_temp(&out));
}

#[test]
fn zip_round_trip() {
    round_trip(CompressFormat::Zip, false);
}

#[test]
fn tar_zst_round_trip() {
    round_trip(CompressFormat::TarZst, true);
}

#[test]
fn tar_gz_round_trip() {
    round_trip(CompressFormat::TarGz, true);
}

#[test]
fn zip_replaces_invalid_utf8_names_and_says_so() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join(OsStr::from_bytes(NON_UTF8)), b"x").unwrap();
    let archive = t.path().join("a.zip");
    let sum = compress(
        std::slice::from_ref(&src),
        &archive,
        CompressFormat::Zip,
        &mut no_progress(),
    )
    .unwrap();
    assert!(sum.warnings.iter().any(|n| n.message.contains("UTF-8")));
    let out = t.path().join("out");
    fs::create_dir(&out).unwrap();
    extract(
        &archive,
        &out,
        &ExtractOptions::default(),
        &mut never_asked(),
        &mut no_progress(),
    )
    .unwrap();
    assert_eq!(fs::read(out.join("src/caf\u{fffd}.txt")).unwrap(), b"x");
}

#[test]
fn several_items_and_never_clobber() {
    let t = tempfile::tempdir().unwrap();
    let a = t.path().join("a");
    let b = t.path().join("other/a"); // same name as the first item
    let f = t.path().join("file.txt");
    fs::create_dir_all(a.join("sub")).unwrap();
    fs::create_dir_all(&b).unwrap();
    fs::write(a.join("sub/x"), b"x").unwrap();
    fs::write(b.join("y"), b"y").unwrap();
    fs::write(&f, b"f").unwrap();
    let items = vec![a.clone(), b.clone(), f.clone()];
    let name = default_archive_name(&items, CompressFormat::Zip);
    assert_eq!(name, "Archive.zip");
    let archive = t.path().join(&name);
    let sum = compress(&items, &archive, CompressFormat::Zip, &mut no_progress()).unwrap();
    assert!(sum.warnings.iter().any(|n| n.message.contains("a (2)")));
    assert_eq!(
        top_level_folder(&archive, &mut no_progress()).unwrap(),
        None
    );

    // The destination exists: refused, untouched, no temporary file left.
    let before = fs::read(&archive).unwrap();
    let e = compress(&items, &archive, CompressFormat::Zip, &mut no_progress()).unwrap_err();
    assert!(matches!(e, Error::AlreadyExists(_)), "{e:?}");
    assert_eq!(fs::read(&archive).unwrap(), before);
    assert!(!has_temp(t.path()));

    let out = t.path().join("out");
    fs::create_dir(&out).unwrap();
    extract(
        &archive,
        &out,
        &ExtractOptions::default(),
        &mut never_asked(),
        &mut no_progress(),
    )
    .unwrap();
    assert_eq!(fs::read(out.join("a/sub/x")).unwrap(), b"x");
    assert_eq!(fs::read(out.join("a (2)/y")).unwrap(), b"y");
    assert_eq!(fs::read(out.join("file.txt")).unwrap(), b"f");
}

#[test]
fn archive_inside_the_compressed_folder_is_not_archived() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("x"), b"x").unwrap();
    let archive = src.join("src.tar.gz");
    compress(
        std::slice::from_ref(&src),
        &archive,
        CompressFormat::TarGz,
        &mut no_progress(),
    )
    .unwrap();
    let out = t.path().join("out");
    fs::create_dir(&out).unwrap();
    extract(
        &archive,
        &out,
        &ExtractOptions::default(),
        &mut never_asked(),
        &mut no_progress(),
    )
    .unwrap();
    assert_eq!(
        list(&out),
        vec![PathBuf::from("src"), PathBuf::from("src/x")]
    );
}

#[test]
fn cancelled_compression_leaves_nothing() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    make_tree(&src, false);
    let archive = t.path().join("c.tar.zst");
    let e = compress(
        std::slice::from_ref(&src),
        &archive,
        CompressFormat::TarZst,
        &mut |p| {
            if p.read > 0 {
                Err(everyfile_archive::Cancelled)
            } else {
                Ok(())
            }
        },
    )
    .unwrap_err();
    assert!(matches!(e, Error::Cancelled));
    assert!(!archive.exists());
    assert!(!has_temp(t.path()));
}

/// tar.xz, tar.bz2 and plain tar made by other encoders, detected by their first bytes
/// even under a misleading name.
#[test]
fn reads_every_tar_flavour() {
    let t = tempfile::tempdir().unwrap();
    let mut b = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_gnu();
    h.set_size(5);
    h.set_mode(0o640);
    b.append_data(&mut h, "pkg/hello.txt", &b"hello"[..])
        .unwrap();
    let tar = b.into_inner().unwrap();

    let mut xz = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::default()).unwrap();
    xz.write_all(&tar).unwrap();
    let xz = xz.finish().unwrap();
    let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
    bz.write_all(&tar).unwrap();
    let bz = bz.finish().unwrap();
    let zst = zstd::encode_all(&tar[..], 3).unwrap();

    for (name, bytes, format) in [
        ("a.tar.xz", xz.clone(), Format::TarXz),
        ("a.tar.bz2", bz.clone(), Format::TarBz2),
        ("a.tar", tar.clone(), Format::Tar),
        ("a.tzst", zst.clone(), Format::TarZst),
        ("misnamed.zip", xz, Format::TarXz),
        ("noext", bz, Format::TarBz2),
    ] {
        let archive = t.path().join(name);
        fs::write(&archive, &bytes).unwrap();
        assert_eq!(detect_format(&archive).unwrap(), format, "{name}");
        let out = t.path().join(format!("out-{name}"));
        fs::create_dir(&out).unwrap();
        let sum = extract(
            &archive,
            &out,
            &ExtractOptions::default(),
            &mut never_asked(),
            &mut no_progress(),
        )
        .unwrap();
        assert_eq!(sum.entries, 1, "{name}");
        let f = out.join("pkg/hello.txt");
        assert_eq!(fs::read(&f).unwrap(), b"hello", "{name}");
        assert_eq!(
            fs::metadata(&f).unwrap().permissions().mode() & 0o777,
            0o640 & !umask()
        );
    }
}
