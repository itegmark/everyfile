//! Incremental index updates against a real directory tree (TRD ENG-5, TEST-2): after each
//! change on disk the affected folders are re-read and applied, and the result must equal a
//! fresh scan in contents, kinds, sizes, folder totals (IDX-1), search results and scopes.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use everyfile_core::scan::{self, Progress, ScanOptions};
use everyfile_core::update::{read_dir, read_subtree};
use everyfile_core::{
    Change, Index, Kind, Meta, Query, Scope, SearchOptions, Snapshot, Sort, SortKey, UpdateOptions,
    UpdateReport, search, search_in, store,
};

fn tree(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&root);
    for d in ["a/b", "c", "skipme/deep"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    for (f, len) in [
        ("top.txt", 10),
        ("a/one.txt", 1),
        ("a/b/two.rs", 100),
        ("a/b/three.rs", 200),
        ("c/four.md", 5),
        ("skipme/deep/hidden.txt", 1),
    ] {
        fs::write(root.join(f), vec![b'x'; len]).unwrap();
    }
    fs::canonicalize(root).unwrap()
}

fn options(root: &Path) -> ScanOptions {
    ScanOptions {
        roots: vec![root.to_path_buf()],
        exclude: vec![root.join("skipme")],
        skip_special_mounts: false,
        threads: 2,
        low_priority: false,
    }
}

fn scan_snapshot(root: &Path) -> Snapshot {
    let (raw, _) = scan::scan(&options(root), &Progress::default()).unwrap();
    let index = Index::build(raw);
    let meta = Meta::collect(&index, &AtomicBool::new(false)).unwrap();
    Snapshot {
        index: Arc::new(index),
        meta: Some(Arc::new(meta)),
        scanned_at: SystemTime::now(),
    }
}

fn update_opts(root: &Path) -> UpdateOptions {
    UpdateOptions::from_scan_options(&options(root))
}

/// Re-reads `dirs`, then reads and applies everything the report calls unread.
fn reread(snap: &Snapshot, root: &Path, dirs: &[&Path]) -> (Snapshot, UpdateReport) {
    let opts = update_opts(root);
    let changes: Vec<Change> = dirs
        .iter()
        .map(|d| Change::Listed(read_dir(d).unwrap()))
        .collect();
    let (mut snap, first) = snap.apply_changes(changes, &opts).unwrap();
    let mut report = first.clone();
    while !report.unread.is_empty() {
        let mut changes = Vec::new();
        for dir in &report.unread {
            for l in read_subtree(dir, &opts, 10_000).unwrap() {
                changes.push(Change::Listed(l));
            }
        }
        (snap, report) = snap.apply_changes(changes, &opts).unwrap();
    }
    (snap, first)
}

/// Every entry as relative path → (kind, size), folders with their totals.
fn contents(snap: &Snapshot, root: &Path) -> BTreeMap<String, (Kind, u64)> {
    let meta = snap.meta.as_ref().unwrap();
    (0..snap.index.len() as u32)
        .map(|id| {
            let p = snap.index.full_path(id);
            let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
            (rel, (snap.index.kind(id), meta.size(id)))
        })
        .collect()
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
    paths(snap, root, &ids)
}

/// File names only: equal names tie-break by id, and ids differ between any two scans.
fn names(paths: Vec<String>) -> Vec<String> {
    paths
        .into_iter()
        .map(|p| p.rsplit('/').next().unwrap_or_default().to_string())
        .collect()
}

fn find_in(snap: &Snapshot, root: &Path, dir: &Path, q: &str) -> Vec<String> {
    let query = Query::parse(q, SearchOptions::default()).unwrap();
    let d = snap
        .index
        .lookup(dir.as_os_str().as_encoded_bytes())
        .unwrap();
    let scope = Scope {
        within: Some(snap.index.subtree_ranks(d)),
        exclude: Vec::new(),
    };
    let ids = search_in(
        &snap.index,
        snap.meta.as_deref(),
        &query,
        Sort::default(),
        &scope,
        &AtomicBool::new(false),
    )
    .unwrap();
    paths(snap, root, &ids)
}

fn paths(snap: &Snapshot, root: &Path, ids: &[u32]) -> Vec<String> {
    ids.iter()
        .map(|&id| {
            let p = snap.index.full_path(id);
            p.strip_prefix(root).unwrap().to_string_lossy().into_owned()
        })
        .collect()
}

/// The updated snapshot answers exactly like a fresh scan.
fn assert_like_rescan(snap: &Snapshot, root: &Path) {
    let fresh = scan_snapshot(root);
    assert_eq!(contents(snap, root), contents(&fresh, root));
    let by_path = Sort {
        key: SortKey::Path,
        descending: false,
    };
    for q in ["", "txt", "*.rs", "folders:", "size:>50", "a/"] {
        assert_eq!(
            names(find(snap, root, q)),
            names(find(&fresh, root, q)),
            "query {q:?}"
        );
        assert_eq!(
            find_sorted(snap, root, q, by_path),
            find_sorted(&fresh, root, q, by_path),
            "query {q:?} in path order"
        );
    }
    for dir in [root.to_path_buf(), root.join("a"), root.join("c")] {
        if dir.exists() {
            assert_eq!(
                names(find_in(snap, root, &dir, "")),
                names(find_in(&fresh, root, &dir, "")),
                "scope {}",
                dir.display()
            );
        }
    }
}

#[test]
fn add_file() {
    let root = tree("upd-add");
    let snap = scan_snapshot(&root);
    fs::write(root.join("a/b/new.txt"), b"12345").unwrap();
    let (snap, r) = reread(&snap, &root, &[&root.join("a/b")]);
    assert_eq!((r.added, r.removed), (1, 0));
    assert_eq!(find(&snap, &root, "new.txt"), vec!["a/b/new.txt"]);
    let a = snap
        .index
        .lookup(root.join("a").as_os_str().as_encoded_bytes())
        .unwrap();
    assert_eq!(snap.meta.as_ref().unwrap().size(a), 1 + 100 + 200 + 5);
    assert_like_rescan(&snap, &root);
}

#[test]
fn remove_file() {
    let root = tree("upd-remove");
    let snap = scan_snapshot(&root);
    fs::remove_file(root.join("a/b/two.rs")).unwrap();
    let (snap, r) = reread(&snap, &root, &[&root.join("a/b")]);
    assert_eq!((r.added, r.removed), (0, 1));
    assert!(find(&snap, &root, "two").is_empty());
    assert_like_rescan(&snap, &root);
}

#[test]
fn rename_file_within_and_across_folders() {
    let root = tree("upd-rename");
    let snap = scan_snapshot(&root);
    fs::rename(root.join("a/one.txt"), root.join("a/uno.txt")).unwrap();
    let (snap, _) = reread(&snap, &root, &[&root.join("a")]);
    assert_eq!(find(&snap, &root, "uno"), vec!["a/uno.txt"]);
    assert!(find(&snap, &root, "one.txt").is_empty());
    assert_like_rescan(&snap, &root);

    fs::rename(root.join("c/four.md"), root.join("a/b/four.md")).unwrap();
    let (snap, _) = reread(&snap, &root, &[&root.join("c"), &root.join("a/b")]);
    assert_eq!(find(&snap, &root, "four"), vec!["a/b/four.md"]);
    assert_like_rescan(&snap, &root);
}

#[test]
fn new_subdirectory_and_its_contents_once_read() {
    let root = tree("upd-newdir");
    let snap = scan_snapshot(&root);
    fs::create_dir_all(root.join("c/fresh/deeper")).unwrap();
    fs::write(root.join("c/fresh/deeper/leaf.txt"), b"abc").unwrap();
    let opts = update_opts(&root);

    // Reading only the parent adds the folder and reports it as unread.
    let (half, r) = snap
        .apply_changes([Change::Listed(read_dir(&root.join("c")).unwrap())], &opts)
        .unwrap();
    assert_eq!(r.added, 1);
    assert_eq!(r.unread, vec![root.join("c/fresh")]);
    assert_eq!(find(&half, &root, "fresh"), vec!["c/fresh"]);
    assert!(find(&half, &root, "leaf").is_empty());

    // Reading its subtree brings in the contents.
    let changes = read_subtree(&root.join("c/fresh"), &opts, 100)
        .unwrap()
        .into_iter()
        .map(Change::Listed);
    let (full, r) = half.apply_changes(changes, &opts).unwrap();
    assert!(r.unread.is_empty());
    assert_eq!(r.added, 2);
    assert_eq!(find(&full, &root, "leaf"), vec!["c/fresh/deeper/leaf.txt"]);
    assert_like_rescan(&full, &root);
}

#[test]
fn removed_subdirectory_takes_its_subtree() {
    let root = tree("upd-rmdir");
    let snap = scan_snapshot(&root);
    fs::remove_dir_all(root.join("a")).unwrap();
    let (snap, r) = reread(&snap, &root, &[&root]);
    assert_eq!(r.removed, 5, "a, a/one.txt, a/b, a/b/two.rs, a/b/three.rs");
    assert!(find(&snap, &root, ".rs").is_empty());
    assert!(
        snap.index
            .lookup(root.join("a/b").as_os_str().as_encoded_bytes())
            .is_none()
    );
    assert_like_rescan(&snap, &root);

    // Change::Removed does the same without a listing.
    let root2 = tree("upd-rmdir2");
    let snap2 = scan_snapshot(&root2);
    fs::remove_dir_all(root2.join("a")).unwrap();
    let (snap2, r) = snap2
        .apply_changes([Change::Removed(root2.join("a"))], &update_opts(&root2))
        .unwrap();
    assert_eq!(r.removed, 5);
    assert_like_rescan(&snap2, &root2);
}

#[test]
fn renamed_directory_is_read_again() {
    let root = tree("upd-mvdir");
    let snap = scan_snapshot(&root);
    fs::rename(root.join("a"), root.join("c/moved")).unwrap();
    let (snap, r) = reread(&snap, &root, &[&root, &root.join("c")]);
    assert_eq!(r.unread, vec![root.join("c/moved")]);
    assert_eq!(
        find(&snap, &root, "*.rs"),
        vec!["c/moved/b/three.rs", "c/moved/b/two.rs"]
    );
    assert_like_rescan(&snap, &root);
}

#[test]
fn repeated_updates() {
    let root = tree("upd-repeat");
    let mut snap = scan_snapshot(&root);
    for i in 0..20 {
        let dir = root.join(if i % 2 == 0 { "a/b" } else { "c" });
        fs::write(dir.join(format!("f{i}.dat")), vec![0u8; i]).unwrap();
        if i >= 3 {
            let old = root.join(if (i - 3) % 2 == 0 { "a/b" } else { "c" });
            fs::remove_file(old.join(format!("f{}.dat", i - 3))).unwrap();
            if old != dir {
                (snap, _) = reread(&snap, &root, &[&old]);
            }
        }
        if i % 5 == 0 {
            fs::create_dir(root.join(format!("d{i}"))).unwrap();
            fs::write(root.join(format!("d{i}/inner")), b"z").unwrap();
            (snap, _) = reread(&snap, &root, &[&root]);
        }
        (snap, _) = reread(&snap, &root, &[&dir]);
        assert_like_rescan(&snap, &root);
    }
}

#[test]
fn excluded_folder_contents_stay_out() {
    let root = tree("upd-exclude");
    let snap = scan_snapshot(&root);
    fs::write(root.join("skipme/new-secret.txt"), b"s").unwrap();
    let (snap, r) = reread(&snap, &root, &[&root.join("skipme")]);
    assert_eq!(r.added, 0);
    assert!(find(&snap, &root, "secret").is_empty());
    assert_like_rescan(&snap, &root);
}

#[test]
fn save_and_load_after_updates() {
    let root = tree("upd-save");
    let snap = scan_snapshot(&root);
    fs::write(root.join("c/saved.txt"), b"1234567").unwrap();
    fs::remove_dir_all(root.join("a/b")).unwrap();
    fs::create_dir(root.join("a/nb")).unwrap();
    fs::write(root.join("a/nb/k.txt"), b"k").unwrap();
    let (snap, _) = reread(&snap, &root, &[&root.join("c"), &root.join("a")]);

    let file = root.with_extension("index.bin");
    let key = options(&root).cache_key();
    store::save(&file, &snap, &key).unwrap();
    let loaded = store::load(&file, &key).unwrap();
    assert_eq!(contents(&loaded, &root), contents(&snap, &root));
    assert_eq!(loaded.index.by_path(), snap.index.by_path());
    assert_eq!(loaded.index.by_name(), snap.index.by_name());
    assert_like_rescan(&loaded, &root);
    let _ = fs::remove_file(file);
}

#[test]
fn scopes_after_updates() {
    let root = tree("upd-scope");
    let snap = scan_snapshot(&root);
    // Names that sort before, between and after the existing ones, so new entries land in
    // every part of the path order.
    for (d, f) in [
        ("a", "0first.txt"),
        ("a/b", "mid.txt"),
        ("c", "zzz.txt"),
        ("", "aaa.txt"),
    ] {
        fs::write(root.join(d).join(f), b"x").unwrap();
    }
    fs::create_dir(root.join("a/b/sub")).unwrap();
    fs::write(root.join("a/b/sub/deep.txt"), b"x").unwrap();
    let dirs = [
        root.join("a"),
        root.join("a/b"),
        root.join("c"),
        root.clone(),
    ];
    let refs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
    let (snap, _) = reread(&snap, &root, &refs);

    assert_eq!(
        find_in(&snap, &root, &root.join("a/b"), "txt"),
        vec!["a/b/sub/deep.txt", "a/b/mid.txt"]
    );
    assert_eq!(
        find_in(&snap, &root, &root.join("c"), ""),
        vec!["c", "c/four.md", "c/zzz.txt"]
    );
    let a = snap
        .index
        .lookup(root.join("a").as_os_str().as_encoded_bytes())
        .unwrap();
    let r = snap.index.subtree_ranks(a);
    let in_a: Vec<String> = snap.index.by_path()[r.start as usize..r.end as usize]
        .iter()
        .map(|&id| paths(&snap, &root, &[id])[0].clone())
        .collect();
    assert!(
        in_a.iter().all(|p| p == "a" || p.starts_with("a/")),
        "{in_a:?}"
    );
    assert_eq!(in_a.len(), 9);
    assert_like_rescan(&snap, &root);
}
