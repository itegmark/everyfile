//! TRD TEST-3: every operation against real temporary folders, with scripted answers to the
//! job's questions: conflicts, errors, special files, cross-file-system moves, cancellation
//! and undo/redo round trips.

use std::collections::VecDeque;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use everyfile_fs::ops::{
    Answer, Control, ErrorClass, History, Job, Outcome, Progress, Question, Record, Reply, Step,
    run,
};
use everyfile_fs::trash::{self, TrashCfg};

/// Answers questions from a script and remembers them.
struct Script {
    replies: Mutex<VecDeque<Reply>>,
    asked: Mutex<Vec<Question>>,
}

impl Script {
    fn new(replies: &[Reply]) -> Script {
        Script {
            replies: Mutex::new(replies.iter().copied().collect()),
            asked: Mutex::new(Vec::new()),
        }
    }

    fn ask(&self, q: Question) -> Reply {
        self.asked.lock().unwrap().push(q.clone());
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected question: {q:?}"))
    }

    fn asked(&self) -> Vec<Question> {
        self.asked.lock().unwrap().clone()
    }
}

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    trash: TrashCfg,
}

impl Env {
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let trash = TrashCfg {
            home: root.join(".data/Trash"),
            uid: rustix::process::getuid().as_raw(),
            mounts: vec![PathBuf::from("/")],
        };
        Env {
            _dir: dir,
            root,
            trash,
        }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn write(&self, rel: &str, body: &str) -> PathBuf {
        let p = self.p(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, body).unwrap();
        p
    }

    fn mkdir(&self, rel: &str) -> PathBuf {
        let p = self.p(rel);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn run(&self, job: Job, script: &Script) -> Outcome {
        run(
            job,
            &Progress::default(),
            &Control::default(),
            &|q| script.ask(q),
            &self.trash,
        )
    }

    fn quiet(&self, job: Job) -> Outcome {
        self.run(job, &Script::new(&[]))
    }

    fn undo(&self, record: Record) -> Outcome {
        self.quiet(Job::Undo { record })
    }
}

fn read(p: &Path) -> String {
    fs::read_to_string(p).unwrap()
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn reply(answer: Answer) -> Reply {
    Reply {
        answer,
        for_all: false,
    }
}

fn for_all(answer: Answer) -> Reply {
    Reply {
        answer,
        for_all: true,
    }
}

#[test]
fn copy_keeps_times_and_mode_drops_setuid_and_undoes() {
    let e = Env::new();
    let f = e.write("a/tool.sh", "#!/bin/sh\n");
    fs::set_permissions(&f, fs::Permissions::from_mode(0o4755)).unwrap();
    let old = filetime(&f, 1_600_000_000);
    let dest = e.mkdir("b");
    let out = e.quiet(Job::Copy {
        sources: vec![f.clone()],
        dest: dest.clone(),
    });
    let c = dest.join("tool.sh");
    assert_eq!(out.results, vec![c.clone()]);
    assert_eq!(read(&c), "#!/bin/sh\n");
    let md = fs::metadata(&c).unwrap();
    assert_eq!(md.mode() & 0o7777, 0o755, "setuid dropped, the rest kept");
    assert_eq!(md.mtime(), old);
    assert_eq!(out.record.copies(), 1);
    assert_eq!(names(&dest), ["tool.sh"], "no temporary file left");

    let undone = e.undo(out.record);
    assert!(!c.exists());
    assert!(f.exists(), "the source is never touched by undoing a copy");
    assert!(matches!(undone.record.steps[..], [Step::Uncopied { .. }]));
    let redone = e.undo(undone.record);
    assert_eq!(read(&c), "#!/bin/sh\n");
    assert_eq!(redone.record.copies(), 1);
}

fn filetime(p: &Path, secs: i64) -> i64 {
    let ts = rustix::fs::Timespec {
        tv_sec: secs,
        tv_nsec: 0,
    };
    rustix::fs::utimensat(
        rustix::fs::CWD,
        p,
        &rustix::fs::Timestamps {
            last_access: ts,
            last_modification: ts,
        },
        rustix::fs::AtFlags::empty(),
    )
    .unwrap();
    secs
}

#[test]
fn copy_tree_links_fifos_sockets_hardlinks() {
    let e = Env::new();
    let src = e.mkdir("src/tree");
    e.write("src/tree/sub/deep.txt", "deep");
    e.write("outside/secret.txt", "secret");
    std::os::unix::fs::symlink(e.p("outside"), src.join("link-out")).unwrap();
    std::os::unix::fs::symlink("sub/deep.txt", src.join("rel-link")).unwrap();
    rustix::fs::mknodat(
        rustix::fs::CWD,
        src.join("pipe"),
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o640),
        0,
    )
    .unwrap();
    let _sock = std::os::unix::net::UnixListener::bind(src.join("sock")).unwrap();
    fs::hard_link(src.join("sub/deep.txt"), src.join("hard.txt")).unwrap();
    let dest = e.mkdir("dest");

    let out = e.quiet(Job::Copy {
        sources: vec![src.clone()],
        dest: dest.clone(),
    });
    let t = dest.join("tree");
    assert_eq!(
        names(&t),
        ["hard.txt", "link-out", "pipe", "rel-link", "sub"]
    );
    assert_eq!(
        fs::read_link(t.join("link-out")).unwrap(),
        e.p("outside"),
        "links are copied as links"
    );
    assert!(
        fs::symlink_metadata(t.join("link-out"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_link(t.join("rel-link")).unwrap(),
        Path::new("sub/deep.txt")
    );
    use std::os::unix::fs::FileTypeExt;
    assert!(
        fs::symlink_metadata(t.join("pipe"))
            .unwrap()
            .file_type()
            .is_fifo()
    );
    assert_eq!(out.warnings.len(), 1, "{:?}", out.warnings);
    assert!(out.warnings[0].contains("Sockets"));
    // Hard links inside a copied set become independent files.
    assert_ne!(
        fs::metadata(t.join("hard.txt")).unwrap().ino(),
        fs::metadata(t.join("sub/deep.txt")).unwrap().ino()
    );
    // One step for the new folder; undo removes it all, the link target survives.
    assert_eq!(out.record.steps.len(), 1);
    e.undo(out.record);
    assert!(!t.exists());
    assert_eq!(read(&e.p("outside/secret.txt")), "secret");
}

#[test]
fn copy_into_own_folder_keeps_both() {
    let e = Env::new();
    let f = e.write("d/archive.tar.gz", "x");
    let d = e.mkdir("d/folder");
    let out = e.quiet(Job::Copy {
        sources: vec![f, d],
        dest: e.p("d"),
    });
    assert_eq!(
        names(&e.p("d")),
        [
            "archive (2).tar.gz",
            "archive.tar.gz",
            "folder",
            "folder (2)"
        ]
    );
    assert_eq!(out.results.len(), 2);
}

#[test]
fn conflicts_replace_skip_keep_both_and_for_all() {
    let e = Env::new();
    for n in ["a", "b", "c", "d"] {
        e.write(&format!("src/{n}.txt"), &format!("new {n}"));
        e.write(&format!("dst/{n}.txt"), &format!("old {n}"));
    }
    e.mkdir("src/x");
    e.write("dst/x", "a file where a folder comes");
    let s = Script::new(&[
        reply(Answer::Replace),
        reply(Answer::Skip),
        reply(Answer::KeepBoth),
        reply(Answer::Replace),  // d
        reply(Answer::KeepBoth), // x: folder onto file
    ]);
    let sources: Vec<_> = ["a.txt", "b.txt", "c.txt", "d.txt", "x"]
        .iter()
        .map(|n| e.p("src").join(n))
        .collect();
    let out = e.run(
        Job::Copy {
            sources,
            dest: e.p("dst"),
        },
        &s,
    );
    let dst = e.p("dst");
    assert_eq!(read(&dst.join("a.txt")), "new a");
    assert_eq!(read(&dst.join("b.txt")), "old b");
    assert_eq!(read(&dst.join("c.txt")), "old c");
    assert_eq!(read(&dst.join("c (2).txt")), "new c");
    assert!(dst.join("x (2)").is_dir());
    let asked = s.asked();
    assert_eq!(asked.len(), 5);
    match &asked[4] {
        Question::Conflict {
            replace_allowed, ..
        } => assert!(!replace_allowed, "a file never replaces a folder"),
        q => panic!("{q:?}"),
    }
    match &asked[0] {
        Question::Conflict {
            source_info,
            dest_info,
            ..
        } => {
            assert_eq!(source_info.size, 5);
            assert_eq!(dest_info.size, 5);
        }
        q => panic!("{q:?}"),
    }
    // Replaced files cannot be undone, so only the new copies are in the record.
    assert_eq!(out.record.copies(), 2);

    // "Do this for all conflicts in this job".
    let s = Script::new(&[for_all(Answer::Skip)]);
    let sources: Vec<_> = ["a.txt", "b.txt", "c.txt"]
        .iter()
        .map(|n| e.p("src").join(n))
        .collect();
    e.run(
        Job::Copy {
            sources,
            dest: e.p("dst"),
        },
        &s,
    );
    assert_eq!(s.asked().len(), 1);
}

#[test]
fn folders_merge_and_undo_touches_only_new_items() {
    let e = Env::new();
    e.write("src/photos/new.jpg", "n");
    e.write("src/photos/2026/also-new.jpg", "n2");
    e.write("dst/photos/existing.jpg", "e");
    let out = e.quiet(Job::Copy {
        sources: vec![e.p("src/photos")],
        dest: e.p("dst"),
    });
    assert_eq!(
        names(&e.p("dst/photos")),
        ["2026", "existing.jpg", "new.jpg"]
    );
    assert_eq!(out.record.copies(), 2, "{:?}", out.record.steps);
    e.undo(out.record);
    assert_eq!(
        names(&e.p("dst/photos")),
        ["existing.jpg"],
        "the folder that existed stays"
    );
}

#[test]
fn move_rename_and_undo_redo() {
    let e = Env::new();
    let f = e.write("a/f.txt", "f");
    let d = e.write("a/dir/inner.txt", "i");
    let _ = d;
    let out = e.quiet(Job::Move {
        sources: vec![f.clone(), e.p("a/dir")],
        dest: e.mkdir("b"),
    });
    assert!(!f.exists());
    assert_eq!(names(&e.p("b")), ["dir", "f.txt"]);
    let mut h = History::default();
    h.push(out.record);
    let undone = e.undo(h.take_undo().unwrap());
    h.undone(undone.record);
    assert_eq!(names(&e.p("a")), ["dir", "f.txt"]);
    assert!(names(&e.p("b")).is_empty());
    let redone = e.undo(h.take_redo().unwrap());
    h.redone(redone.record);
    assert_eq!(names(&e.p("b")), ["dir", "f.txt"]);
    assert!(h.peek_undo().is_some() && h.peek_redo().is_none());
}

#[test]
fn move_merges_and_undo_restores_the_removed_folder() {
    let e = Env::new();
    e.write("src/docs/one.txt", "1");
    e.write("src/docs/sub/two.txt", "2");
    e.write("dst/docs/old.txt", "o");
    e.write("dst/docs/sub/old2.txt", "o2");
    let out = e.quiet(Job::Move {
        sources: vec![e.p("src/docs")],
        dest: e.p("dst"),
    });
    assert!(!e.p("src/docs").exists(), "the emptied source is removed");
    assert_eq!(names(&e.p("dst/docs")), ["old.txt", "one.txt", "sub"]);
    assert_eq!(names(&e.p("dst/docs/sub")), ["old2.txt", "two.txt"]);
    e.undo(out.record);
    assert_eq!(names(&e.p("src/docs")), ["one.txt", "sub"]);
    assert_eq!(names(&e.p("src/docs/sub")), ["two.txt"]);
    assert_eq!(names(&e.p("dst/docs")), ["old.txt", "sub"]);
    assert_eq!(names(&e.p("dst/docs/sub")), ["old2.txt"]);
}

#[test]
fn refuses_folder_into_itself() {
    let e = Env::new();
    let d = e.mkdir("d");
    let inner = e.mkdir("d/inner");
    for job in [
        Job::Copy {
            sources: vec![d.clone()],
            dest: inner.clone(),
        },
        Job::Move {
            sources: vec![d.clone()],
            dest: d.clone(),
        },
    ] {
        let out = e.quiet(job);
        assert!(out.refused.is_some());
        assert!(out.record.is_empty());
    }
    assert_eq!(names(&d), ["inner"]);
}

#[test]
fn errors_retry_skip_skip_all_cancel() {
    if rustix::process::getuid().is_root() {
        return; // root reads everything
    }
    let e = Env::new();
    for n in ["1", "2", "3", "4"] {
        let p = e.write(&format!("src/{n}"), n);
        if n != "4" {
            fs::set_permissions(&p, fs::Permissions::from_mode(0o000)).unwrap();
        }
    }
    let sources: Vec<_> = ["1", "2", "3", "4"]
        .iter()
        .map(|n| e.p("src").join(n))
        .collect();
    let s = Script::new(&[reply(Answer::Skip), reply(Answer::SkipAll)]);
    let out = e.run(
        Job::Copy {
            sources: sources.clone(),
            dest: e.mkdir("dst"),
        },
        &s,
    );
    let asked = s.asked();
    assert_eq!(
        asked.len(),
        2,
        "the third error of the same kind is skipped silently"
    );
    match &asked[0] {
        Question::Error { class, .. } => assert_eq!(*class, ErrorClass::Permission),
        q => panic!("{q:?}"),
    }
    assert_eq!(names(&e.p("dst")), ["4"]);
    assert_eq!(out.results.len(), 1);

    let s = Script::new(&[reply(Answer::Cancel)]);
    let out = e.run(
        Job::Copy {
            sources,
            dest: e.mkdir("dst2"),
        },
        &s,
    );
    assert!(out.cancelled);
    assert!(names(&e.p("dst2")).is_empty());
    for n in ["1", "2", "3"] {
        fs::set_permissions(e.p("src").join(n), fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[test]
fn cancel_leaves_no_partial_file() {
    let e = Env::new();
    let big = e.p("big.bin");
    {
        let f = fs::File::create(&big).unwrap();
        // Data, not a hole, so the copy really writes; reflink is not offered by tmpfs.
        use std::io::Write;
        let mut w = std::io::BufWriter::new(f);
        let chunk = vec![7u8; 1 << 20];
        for _ in 0..64 {
            w.write_all(&chunk).unwrap();
        }
    }
    let dest = e.mkdir("dest");
    let control = Control::default();
    let progress = Progress::default();
    let out = std::thread::scope(|s| {
        let h = s.spawn(|| {
            run(
                Job::Copy {
                    sources: vec![big.clone()],
                    dest: dest.clone(),
                },
                &progress,
                &control,
                &|q| panic!("unexpected {q:?}"),
                &e.trash,
            )
        });
        while progress
            .bytes_done
            .load(std::sync::atomic::Ordering::Relaxed)
            == 0
            && !h.is_finished()
        {
            std::thread::yield_now();
        }
        control.cancel();
        h.join().unwrap()
    });
    if out.cancelled {
        assert!(names(&dest).is_empty(), "{:?}", names(&dest));
    } else {
        // The copy finished before the cancel arrived: it must then be complete.
        assert_eq!(fs::metadata(dest.join("big.bin")).unwrap().len(), 64 << 20);
    }
}

#[test]
fn pause_and_resume() {
    let e = Env::new();
    let f = e.write("f", "x");
    let control = Control::default();
    control.set_paused(true);
    let progress = Progress::default();
    std::thread::scope(|s| {
        let h = s.spawn(|| {
            run(
                Job::Copy {
                    sources: vec![f.clone()],
                    dest: e.mkdir("d"),
                },
                &progress,
                &control,
                &|q| panic!("{q:?}"),
                &e.trash,
            )
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!h.is_finished(), "a paused job waits");
        control.set_paused(false);
        let out = h.join().unwrap();
        assert!(!out.cancelled);
    });
    assert!(e.p("d/f").exists());
}

#[test]
fn trash_restore_through_undo_and_conflicting_restore() {
    let e = Env::new();
    let f = e.write("work/notes.txt", "n");
    let out = e.quiet(Job::Trash {
        items: vec![f.clone()],
    });
    assert!(!f.exists());
    assert_eq!(trash::list(&e.trash).len(), 1);
    let undone = e.undo(out.record);
    assert_eq!(read(&f), "n");
    assert!(trash::list(&e.trash).is_empty());
    // Redo trashes it again.
    e.undo(undone.record);
    assert!(!f.exists());
    // Restore onto a new file of the same name: Keep both.
    e.write("work/notes.txt", "newer");
    let items = trash::list(&e.trash);
    let s = Script::new(&[reply(Answer::KeepBoth)]);
    let out = e.run(Job::Restore { items }, &s);
    assert_eq!(names(&e.p("work")), ["notes (2).txt", "notes.txt"]);
    assert_eq!(read(&e.p("work/notes (2).txt")), "n");
    assert_eq!(out.results, vec![e.p("work/notes (2).txt")]);
    // Restore recreates missing folders.
    let g = e.write("gone/deeper/g.txt", "g");
    e.quiet(Job::Trash {
        items: vec![g.clone()],
    });
    fs::remove_dir_all(e.p("gone")).unwrap();
    e.quiet(Job::Restore {
        items: trash::list(&e.trash),
    });
    assert_eq!(read(&g), "g");
    // Erase.
    let h = e.write("h", "h");
    e.quiet(Job::Trash { items: vec![h] });
    e.quiet(Job::Erase {
        items: trash::list(&e.trash),
    });
    assert!(trash::list(&e.trash).is_empty());
}

#[test]
fn undo_refuses_changed_items() {
    let e = Env::new();
    let f = e.write("a/f", "1");
    let out = e.quiet(Job::Copy {
        sources: vec![f],
        dest: e.mkdir("b"),
    });
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(e.p("b/f"), "edited after the copy").unwrap();
    let undone = e.undo(out.record);
    assert!(undone.refused.unwrap().contains("changed"));
    assert_eq!(read(&e.p("b/f")), "edited after the copy");
}

#[test]
fn rename_checks_case_and_undo() {
    let e = Env::new();
    let f = e.write("d/Report.TXT", "r");
    e.write("d/taken", "t");
    let out = e.quiet(Job::Rename {
        path: f.clone(),
        name: b"a/b".to_vec(),
    });
    assert!(out.refused.is_some());
    let s = Script::new(&[reply(Answer::Skip)]);
    let out = e.run(
        Job::Rename {
            path: f.clone(),
            name: b"taken".to_vec(),
        },
        &s,
    );
    assert!(
        out.record.is_empty() && f.exists(),
        "an existing name is never replaced"
    );
    let out = e.quiet(Job::Rename {
        path: f.clone(),
        name: b"report.txt".to_vec(),
    });
    assert_eq!(names(&e.p("d")), ["report.txt", "taken"]);
    e.undo(out.record);
    assert_eq!(names(&e.p("d")), ["Report.TXT", "taken"]);
}

#[test]
fn new_folder_and_file_undo() {
    let e = Env::new();
    let d = e.mkdir("d");
    let out = e.quiet(Job::NewFolder {
        dir: d.clone(),
        name: b"New folder".to_vec(),
    });
    assert!(d.join("New folder").is_dir());
    let rec = out.record;
    let out2 = e.quiet(Job::NewFile {
        dir: d.clone(),
        name: b"New text document.txt".to_vec(),
        template: None,
    });
    assert_eq!(
        fs::metadata(d.join("New text document.txt")).unwrap().len(),
        0
    );
    e.undo(out2.record);
    assert!(!d.join("New text document.txt").exists());
    // A new folder that got contents since is not removed.
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(d.join("New folder/kept"), "k").unwrap();
    let r = e.undo(rec);
    assert!(r.refused.is_some());
    assert!(d.join("New folder/kept").exists());
    // From a template.
    let t = e.write("Templates/Letter.odt", "template body");
    e.quiet(Job::NewFile {
        dir: d.clone(),
        name: b"Letter.odt".to_vec(),
        template: Some(t),
    });
    assert_eq!(read(&d.join("Letter.odt")), "template body");
}

#[test]
fn delete_never_follows_links() {
    let e = Env::new();
    e.write("keep/precious", "p");
    let gone = e.mkdir("gone");
    std::os::unix::fs::symlink(e.p("keep"), gone.join("link")).unwrap();
    e.write("gone/sub/f", "f");
    let out = e.quiet(Job::Delete {
        items: vec![gone.clone()],
    });
    assert!(!gone.exists());
    assert_eq!(read(&e.p("keep/precious")), "p");
    assert!(out.record.is_empty(), "permanent delete is not undoable");
}

#[test]
fn links_and_undo() {
    let e = Env::new();
    let f = e.write("a/target.txt", "t");
    let out = e.quiet(Job::Link {
        sources: vec![f.clone()],
        dest: e.mkdir("b"),
    });
    let l = e.p("b/target.txt");
    assert_eq!(fs::read_link(&l).unwrap(), f);
    let u = e.undo(out.record);
    assert!(fs::symlink_metadata(&l).is_err());
    assert!(f.exists());
    e.undo(u.record);
    assert_eq!(fs::read_link(&l).unwrap(), f);
}

/// OPS-11 across two real file systems (two tmpfs mounts), when the machine has them.
#[test]
fn move_across_file_systems() {
    let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
        eprintln!("no /dev/shm; skipped");
        return;
    };
    let e = Env::new();
    if fs::metadata(other.path()).unwrap().dev() == fs::metadata(&e.root).unwrap().dev() {
        eprintln!("/dev/shm is on the same file system; skipped");
        return;
    }
    let other = fs::canonicalize(other.path()).unwrap();
    e.write("src/tree/a.txt", "a");
    e.write("src/tree/sub/b.txt", "b");
    std::os::unix::fs::symlink("a.txt", e.p("src/tree/l")).unwrap();
    let f = e.write("src/single.txt", "s");
    let out = e.quiet(Job::Move {
        sources: vec![e.p("src/tree"), f.clone()],
        dest: other.clone(),
    });
    assert!(
        !e.p("src/tree").exists() && !f.exists(),
        "sources deleted after the copy"
    );
    assert_eq!(read(&other.join("tree/sub/b.txt")), "b");
    assert_eq!(
        fs::read_link(other.join("tree/l")).unwrap(),
        Path::new("a.txt")
    );
    assert_eq!(out.record.steps.len(), 2, "{:?}", out.record.steps);
    assert!(
        out.record
            .steps
            .iter()
            .all(|s| matches!(s, Step::Moved { .. }))
    );
    // Undo moves them back across again.
    e.undo(out.record);
    assert_eq!(read(&e.p("src/tree/sub/b.txt")), "b");
    assert_eq!(read(&f), "s");
    assert!(names(&other).is_empty());

    // A conflict inside a cross-drive merge: skipped files keep their sources.
    e.write("src2/m/keep.txt", "src version");
    e.write("src2/m/go.txt", "go");
    fs::create_dir_all(other.join("m")).unwrap();
    fs::write(other.join("m/keep.txt"), "dest version").unwrap();
    let s = Script::new(&[reply(Answer::Skip)]);
    e.run(
        Job::Move {
            sources: vec![e.p("src2/m")],
            dest: other.clone(),
        },
        &s,
    );
    assert_eq!(read(&e.p("src2/m/keep.txt")), "src version");
    assert!(!e.p("src2/m/go.txt").exists());
    assert_eq!(read(&other.join("m/go.txt")), "go");
    assert_eq!(read(&other.join("m/keep.txt")), "dest version");
}

#[test]
fn progress_counts() {
    let e = Env::new();
    e.write("s/a", "12345");
    e.write("s/b/c", "123");
    let progress = Progress::default();
    run(
        Job::Copy {
            sources: vec![e.p("s")],
            dest: e.mkdir("d"),
        },
        &progress,
        &Control::default(),
        &|q| panic!("{q:?}"),
        &e.trash,
    );
    use std::sync::atomic::Ordering::Relaxed;
    assert_eq!(progress.bytes_total.load(Relaxed), 8);
    assert_eq!(progress.bytes_done.load(Relaxed), 8);
    assert_eq!(progress.items_total.load(Relaxed), 4);
    assert_eq!(progress.items_done.load(Relaxed), 4);
}

/// /dev/shm as a second file system, when it is one (the cross-drive tests need it).
fn other_drive(e: &Env) -> Option<(tempfile::TempDir, PathBuf)> {
    let other = tempfile::tempdir_in("/dev/shm").ok()?;
    if fs::metadata(other.path()).unwrap().dev() == fs::metadata(&e.root).unwrap().dev() {
        eprintln!("/dev/shm is on the same file system; skipped");
        return None;
    }
    let p = fs::canonicalize(other.path()).unwrap();
    Some((other, p))
}

/// Review finding 1: a cross-drive move must not delete a source that was edited after it
/// was copied (an editor's save by rename, or an append), even when a question holds the
/// job between the copy and the delete.
#[test]
fn cross_drive_move_keeps_sources_edited_meanwhile() {
    let e = Env::new();
    let Some((_keep, other)) = other_drive(&e) else {
        return;
    };
    // Conflicts made first and last, so that whatever order the folder is read in, one
    // question comes after most files were copied.
    fs::create_dir_all(other.join("m")).unwrap();
    for c in ["conflict1.txt", "conflict2.txt"] {
        fs::write(other.join("m").join(c), "dest").unwrap();
    }
    e.write("m/conflict1.txt", "src");
    for i in 0..20 {
        e.write(&format!("m/f{i:02}.txt"), "old");
    }
    e.write("m/conflict2.txt", "src");
    let round = std::sync::atomic::AtomicUsize::new(0);
    let edit = |i: usize, tag: &str| {
        let p = e.p(&format!("m/f{i:02}.txt"));
        if i.is_multiple_of(2) {
            let tmp = e.p(&format!("m/.f{i:02}.tmp"));
            fs::write(&tmp, tag).unwrap();
            fs::rename(&tmp, &p).unwrap();
        } else {
            use std::io::Write;
            let mut f = fs::OpenOptions::new().append(true).open(&p).unwrap();
            f.write_all(tag.as_bytes()).unwrap();
        }
    };
    let out = run(
        Job::Move {
            sources: vec![e.p("m")],
            dest: other.clone(),
        },
        &Progress::default(),
        &Control::default(),
        &|q| {
            assert!(matches!(q, Question::Conflict { .. }), "{q:?}");
            let n = round.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            (0..20).for_each(|i| edit(i, &format!("+edit{n}")));
            reply(Answer::Skip)
        },
        &e.trash,
    );
    assert_eq!(round.load(std::sync::atomic::Ordering::SeqCst), 2);
    let mut kept = 0;
    for i in 0..20 {
        let name = format!("f{i:02}.txt");
        let src = e.p(&format!("m/{name}"));
        let versions: Vec<String> = [src.clone(), other.join("m").join(&name)]
            .iter()
            .filter(|p| p.exists())
            .map(|p| read(p))
            .collect();
        assert!(
            versions.iter().any(|v| v.contains("+edit2")),
            "{name}: the last edit was lost; left {versions:?}"
        );
        kept += src.exists() as usize;
    }
    assert!(
        kept > 0 && !out.warnings.is_empty(),
        "keeping edited sources is reported"
    );
    assert_eq!(read(&e.p("m/conflict1.txt")), "src");
    assert_eq!(read(&e.p("m/conflict2.txt")), "src");
}

/// Review finding 4: a cross-drive folder move cancelled midway leaves a record that undo
/// can reverse completely.
#[test]
fn cancelled_cross_drive_folder_move_undoes() {
    let e = Env::new();
    let Some((_keep, other)) = other_drive(&e) else {
        return;
    };
    e.write("src/tree/a.txt", "a");
    e.write("src/tree/sub/b.txt", "b");
    e.write("src/tree/sub/c.txt", "c");
    let locked = e.write("src/tree/sub/locked.txt", "l");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&locked).is_ok() {
        eprintln!("running as root; skipped");
        return;
    }
    let s = Script::new(&[reply(Answer::Cancel)]);
    let out = e.run(
        Job::Move {
            sources: vec![e.p("src/tree")],
            dest: other.clone(),
        },
        &s,
    );
    assert!(out.cancelled);
    assert!(
        matches!(
            out.record.steps.first(),
            Some(Step::Created { dir: true, .. })
        ),
        "{:?}",
        out.record.steps
    );
    let undone = e.undo(out.record);
    assert!(undone.refused.is_none(), "{:?}", undone.refused);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(names(&e.p("src/tree")), ["a.txt", "sub"]);
    assert_eq!(
        names(&e.p("src/tree/sub")),
        ["b.txt", "c.txt", "locked.txt"]
    );
    assert!(names(&other).is_empty(), "{:?}", names(&other));
}

/// Review finding 3: undoing a folder copy deletes the copy, so it is refused when a file
/// was saved deep inside the copy afterwards.
#[test]
fn undo_copy_refused_when_something_inside_changed() {
    let e = Env::new();
    e.write("A/sub/deep/x.txt", "x");
    let dest = e.mkdir("D");
    let out = e.quiet(Job::Copy {
        sources: vec![e.p("A")],
        dest: dest.clone(),
    });
    std::thread::sleep(std::time::Duration::from_millis(50));
    let mine = e.write("D/A/sub/deep/mine.txt", "mine");
    let record = out.record;
    let undone = e.undo(record.clone());
    assert!(undone.refused.is_some(), "undo went ahead");
    assert_eq!(read(&mine), "mine");
    // Without the change, the same undo goes ahead.
    fs::remove_file(&mine).unwrap();
    let out = e.quiet(Job::Copy {
        sources: vec![e.p("A")],
        dest: e.mkdir("D2"),
    });
    let undone = e.undo(out.record);
    assert!(undone.refused.is_none(), "{:?}", undone.refused);
    assert!(names(&e.p("D2")).is_empty());
}

/// Review: replacing a file with a link that points at that file would leave a link to
/// itself and lose the file, so Replace is not offered.
#[test]
fn replace_with_a_link_to_itself_is_not_offered() {
    let e = Env::new();
    let f = e.write("b/f", "real");
    e.mkdir("a");
    std::os::unix::fs::symlink("../b/f", e.p("a/f")).unwrap();
    let s = Script::new(&[reply(Answer::Replace)]);
    e.run(
        Job::Copy {
            sources: vec![e.p("a/f")],
            dest: e.p("b"),
        },
        &s,
    );
    assert!(matches!(
        s.asked().first(),
        Some(Question::Conflict {
            replace_allowed: false,
            ..
        })
    ));
    assert_eq!(read(&f), "real");
    assert!(fs::symlink_metadata(&f).unwrap().is_file());
}

/// An undo stopped part way keeps the steps it did not reach (OPS-13).
#[test]
fn stopped_undo_keeps_the_rest() {
    let e = Env::new();
    let a = e.write("src1/a.txt", "a");
    let b = e.write("src2/b.txt", "b");
    let dest = e.mkdir("dst");
    let out = e.quiet(Job::Move {
        sources: vec![a.clone(), b.clone()],
        dest: dest.clone(),
    });
    assert_eq!(names(&dest), ["a.txt", "b.txt"]);
    // Undo goes last first: b returns, then a cannot (its folder is read-only): Cancel.
    fs::set_permissions(e.p("src1"), fs::Permissions::from_mode(0o555)).unwrap();
    if fs::write(e.p("src1/probe"), "").is_ok() {
        eprintln!("running as root; skipped");
        return;
    }
    let s = Script::new(&[reply(Answer::Cancel)]);
    let undone = e.run(Job::Undo { record: out.record }, &s);
    fs::set_permissions(e.p("src1"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(undone.cancelled);
    assert!(b.exists() && !a.exists());
    let rest = undone.remaining.expect("the rest stays undoable");
    assert_eq!(rest.steps.len(), 1, "{:?}", rest.steps);
    let mut h = History::default();
    h.undone(undone.record);
    h.unfinished(rest, false);
    let again = e.undo(h.take_undo().unwrap());
    assert!(again.refused.is_none(), "{:?}", again.refused);
    assert!(a.exists() && b.exists());
    assert!(names(&dest).is_empty());
}

/// Undoing a case-only rename on a case-insensitive folder (OPS-16). Needs a folder with
/// case folding, given in EVERYFILE_TEST_CASEFOLD_DIR (scripts/test-casefold.sh makes one
/// in a private mount namespace); skipped otherwise.
#[test]
fn case_only_rename_undo_on_casefold() {
    let Some(dir) = std::env::var_os("EVERYFILE_TEST_CASEFOLD_DIR") else {
        eprintln!("EVERYFILE_TEST_CASEFOLD_DIR not set; skipped");
        return;
    };
    let dir = tempfile::tempdir_in(dir).unwrap();
    let d = dir.path().join("d");
    fs::create_dir(&d).unwrap();
    if !std::process::Command::new("chattr")
        .arg("+F")
        .arg(&d)
        .status()
        .is_ok_and(|s| s.success())
    {
        eprintln!("cannot turn on case folding; skipped");
        return;
    }
    let f = d.join("Report.txt");
    fs::write(&f, "r").unwrap();
    assert!(d.join("report.TXT").exists(), "folder does not fold case");
    let e = Env::new();
    let out = e.quiet(Job::Rename {
        path: f.clone(),
        name: b"REPORT.txt".to_vec(),
    });
    assert!(out.refused.is_none(), "{:?}", out.refused);
    assert_eq!(names(&d), ["REPORT.txt"]);
    let undone = e.undo(out.record);
    assert!(undone.refused.is_none(), "{:?}", undone.refused);
    assert!(!undone.cancelled);
    assert_eq!(names(&d), ["Report.txt"]);
    let redone = e.quiet(Job::Undo {
        record: undone.record,
    });
    assert!(redone.refused.is_none(), "{:?}", redone.refused);
    assert_eq!(names(&d), ["REPORT.txt"]);
}

/// OPS-18: compress and extract as jobs, with undo and redo.
#[test]
fn compress_extract_undo_redo() {
    use everyfile_fs::ops::CompressFormat;
    let e = Env::new();
    e.write("src/docs/a.txt", "a");
    e.write("src/docs/sub/b.txt", "b");
    let zip = e.p("out/docs.zip");
    e.mkdir("out");
    let out = e.quiet(Job::Compress {
        sources: vec![e.p("src/docs")],
        dest: zip.clone(),
        format: CompressFormat::Zip,
    });
    assert!(out.refused.is_none(), "{:?}", out.refused);
    assert!(zip.is_file());
    assert_eq!(out.results, std::slice::from_ref(&zip));
    // Undo deletes the archive; redo makes it again.
    let undone = e.undo(out.record);
    assert!(!zip.exists());
    let redone = e.undo(undone.record);
    assert!(redone.refused.is_none(), "{:?}", redone.refused);
    assert!(zip.is_file());

    let ex = e.quiet(Job::Extract {
        archive: zip.clone(),
        dir: e.p("out"),
        new_folder: Some(b"unpacked".to_vec()),
    });
    assert!(ex.refused.is_none(), "{:?}", ex.refused);
    assert_eq!(read(&e.p("out/unpacked/docs/sub/b.txt")), "b");
    assert_eq!(ex.record.copies(), 1, "undo asks first, as for a copy");
    let undone = e.undo(ex.record);
    assert!(!e.p("out/unpacked").exists());
    let redone = e.undo(undone.record);
    assert!(redone.refused.is_none(), "{:?}", redone.refused);
    assert_eq!(read(&e.p("out/unpacked/docs/a.txt")), "a");

    // Extract here: the archive's one folder is new, so undo removes it.
    let here = e.quiet(Job::Extract {
        archive: zip.clone(),
        dir: e.p("here"),
        new_folder: None,
    });
    assert!(here.refused.is_some(), "a missing folder is reported");
    e.mkdir("here");
    let here = e.quiet(Job::Extract {
        archive: zip.clone(),
        dir: e.p("here"),
        new_folder: None,
    });
    assert_eq!(names(&e.p("here")), ["docs"]);
    // Extracting again conflicts: the job asks, and Skip for all leaves things as they are.
    fs::write(e.p("here/docs/a.txt"), "mine").unwrap();
    let s = Script::new(&[for_all(Answer::Skip)]);
    let again = e.run(
        Job::Extract {
            archive: zip.clone(),
            dir: e.p("here"),
            new_folder: None,
        },
        &s,
    );
    assert!(again.refused.is_none(), "{:?}", again.refused);
    assert!(matches!(s.asked()[0], Question::Conflict { .. }));
    assert_eq!(read(&e.p("here/docs/a.txt")), "mine");
    assert_eq!(here.record.steps.len(), 1, "{:?}", here.record.steps);
}

/// OPS-21 through the job: an archive entry that climbs out of the folder is skipped and
/// reported, and nothing is written outside.
#[test]
fn hostile_archive_through_the_job() {
    let e = Env::new();
    let tarball = e.p("evil.tar");
    {
        let mut b = Vec::new();
        // A tar with "../escaped.txt": header written by hand (ustar).
        let name = b"../escaped.txt";
        let body = b"pwned";
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name);
        h[100..107].copy_from_slice(b"0000644");
        h[108..115].copy_from_slice(b"0000000");
        h[116..123].copy_from_slice(b"0000000");
        let size = format!("{:011o}", body.len());
        h[124..135].copy_from_slice(size.as_bytes());
        h[136..147].copy_from_slice(b"00000000000");
        h[156] = b'0';
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|&x| x as u32).sum();
        let sum = format!("{sum:06o}\0 ");
        h[148..156].copy_from_slice(sum.as_bytes());
        b.extend_from_slice(&h);
        let mut data = [0u8; 512];
        data[..body.len()].copy_from_slice(body);
        b.extend_from_slice(&data);
        b.extend_from_slice(&[0u8; 1024]);
        fs::write(&tarball, b).unwrap();
    }
    e.mkdir("x/inside");
    let out = e.quiet(Job::Extract {
        archive: tarball,
        dir: e.p("x/inside"),
        new_folder: Some(b"evil".to_vec()),
    });
    assert!(!e.p("x/escaped.txt").exists());
    assert!(!e.p("x/inside/escaped.txt").exists());
    assert!(
        out.refused.is_some() || !out.warnings.is_empty(),
        "the unsafe entry is reported"
    );
}
