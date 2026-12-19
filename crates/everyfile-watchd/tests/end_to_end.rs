//! The service and the client over a real Unix socket, with a hand-fed event source in place
//! of fanotify (which needs CAP_SYS_ADMIN). Covers SEC-3's rules end to end and TEST-11 as
//! far as one user can: registrations are proved with descriptors, a forged handle is
//! refused, a client only hears about what it registered.

use std::io::{IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread::JoinHandle;
use std::time::Duration;

use everyfile_watchd::client::{ConnectError, Connection, WatchEvent, Watcher, WatcherOptions};
use everyfile_watchd::handle::{handle_of, open_dir};
use everyfile_watchd::protocol::{
    FileHandle, MAX_MESSAGE, Registration, RejectReason, Reply, Request,
};
use everyfile_watchd::service::{ChannelSender, Limits, Server, SourceEvent, bind, channel_source};
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage,
    SendFlags, SocketAddrUnix, SocketFlags, SocketType,
};

const WAIT: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_millis(300);

struct Service {
    sender: ChannelSender,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Service {
    fn start(socket: &Path, limits: Limits) -> Service {
        let listener = bind(socket).unwrap();
        let (source, sender) = channel_source().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut server = Server::new(listener, source, limits);
            server.run(&s).unwrap();
        });
        Service {
            sender,
            stop,
            thread: Some(thread),
        }
    }

    fn changed(&self, dir: &Path) {
        let h = handle_of(open_dir(dir).unwrap().as_fd()).unwrap();
        self.sender.send(SourceEvent::Dir(h));
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.join().unwrap();
        }
    }
}

fn limits() -> Limits {
    Limits {
        coalesce: Duration::from_millis(10),
        ..Limits::default()
    }
}

fn fast() -> WatcherOptions {
    WatcherOptions {
        min_backoff: Duration::from_millis(20),
        max_backoff: Duration::from_millis(100),
    }
}

fn watcher(socket: &Path) -> (Watcher, Receiver<WatchEvent>) {
    let (tx, rx) = channel();
    let w = Watcher::start(socket, fast(), move |ev| {
        let _ = tx.send(ev);
    })
    .unwrap();
    (w, rx)
}

fn dirs(root: &Path, names: &[&str]) -> Vec<PathBuf> {
    names
        .iter()
        .map(|n| {
            let p = root.join(n);
            std::fs::create_dir_all(&p).unwrap();
            p
        })
        .collect()
}

/// Waits until the service has answered every registration sent so far: a change to a
/// registered folder comes back.
fn settle(svc: &Service, rx: &Receiver<WatchEvent>, dir: &Path) {
    svc.changed(dir);
    assert_eq!(
        rx.recv_timeout(WAIT).unwrap(),
        WatchEvent::Changed(dir.into())
    );
}

#[test]
fn changes_reach_only_the_registering_client() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("w.sock");
    let svc = Service::start(&sock, limits());
    let d = dirs(tmp.path(), &["alice", "bob", "both"]);
    let (a, a_rx) = watcher(&sock);
    let (b, b_rx) = watcher(&sock);
    assert!(a.add([d[0].clone(), d[2].clone()]).unwrap().is_empty());
    assert!(b.add([d[1].clone(), d[2].clone()]).unwrap().is_empty());
    settle(&svc, &a_rx, &d[0]);
    settle(&svc, &b_rx, &d[1]);

    svc.changed(&d[0]);
    assert_eq!(
        a_rx.recv_timeout(WAIT).unwrap(),
        WatchEvent::Changed(d[0].clone())
    );
    assert!(
        b_rx.recv_timeout(QUIET).is_err(),
        "bob hears nothing of alice's folder"
    );

    svc.changed(&d[2]);
    assert_eq!(
        a_rx.recv_timeout(WAIT).unwrap(),
        WatchEvent::Changed(d[2].clone())
    );
    assert_eq!(
        b_rx.recv_timeout(WAIT).unwrap(),
        WatchEvent::Changed(d[2].clone())
    );

    svc.sender.send(SourceEvent::Overflow);
    assert_eq!(a_rx.recv_timeout(WAIT).unwrap(), WatchEvent::Lost);
    assert_eq!(b_rx.recv_timeout(WAIT).unwrap(), WatchEvent::Lost);

    // After remove, nothing more for that folder.
    a.remove([d[0].as_path()]);
    std::thread::sleep(QUIET);
    svc.changed(&d[0]);
    assert!(a_rx.recv_timeout(QUIET).is_err());
    assert_eq!(svc.sender.watched().len(), 1, "one file system marked");
}

#[test]
fn unreachable_directories_cannot_be_registered() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("w.sock");
    let _svc = Service::start(&sock, limits());
    let d = dirs(tmp.path(), &["locked/inner"]);
    let locked = tmp.path().join("locked");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let (w, _rx) = watcher(&sock);
    let failed = w.add([d[0].clone()]).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        failed.len(),
        1,
        "the user cannot open it, so cannot register it"
    );
    assert_eq!(failed[0].1.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(w.watched().is_empty());
}

/// A raw protocol client, to send what the library never would.
struct Raw {
    fd: OwnedFd,
}

impl Raw {
    fn connect(sock: &Path, version: u16) -> Raw {
        let fd = rustix::net::socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .unwrap();
        rustix::net::connect(&fd, &SocketAddrUnix::new(sock).unwrap()).unwrap();
        let raw = Raw { fd };
        raw.send(&Request::Hello { version }.encode(), &[]);
        assert!(matches!(raw.recv(), Some(Reply::Hello { .. })));
        raw
    }

    fn send(&self, bytes: &[u8], fds: &[BorrowedFd<'_>]) {
        let mut space = [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(4))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        if !fds.is_empty() {
            assert!(control.push(SendAncillaryMessage::ScmRights(fds)));
        }
        rustix::net::sendmsg(
            &self.fd,
            &[IoSlice::new(bytes)],
            &mut control,
            SendFlags::NOSIGNAL,
        )
        .unwrap();
    }

    fn recv(&self) -> Option<Reply> {
        let mut buf = vec![0u8; MAX_MESSAGE];
        let mut space = [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let tv = rustix::net::sockopt::set_socket_timeout(
            &self.fd,
            rustix::net::sockopt::Timeout::Recv,
            Some(WAIT),
        );
        tv.unwrap();
        let m = rustix::net::recvmsg(
            &self.fd,
            &mut [IoSliceMut::new(&mut buf)],
            &mut control,
            RecvFlags::empty(),
        )
        .ok()?;
        (m.bytes > 0).then(|| Reply::decode(&buf[..m.bytes]).unwrap())
    }

    fn register(&self, id: u32, handle: FileHandle, fds: &[BorrowedFd<'_>]) -> Option<Reply> {
        self.send(
            &Request::Register(vec![Registration { id, handle }]).encode(),
            fds,
        );
        self.recv()
    }
}

#[test]
fn forged_and_malformed_registrations_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("w.sock");
    let svc = Service::start(&sock, limits());
    let d = dirs(tmp.path(), &["victim", "mine"]);
    let victim = handle_of(open_dir(&d[0]).unwrap().as_fd()).unwrap();
    let mine = open_dir(&d[1]).unwrap();
    let raw = Raw::connect(&sock, everyfile_watchd::protocol::VERSION);

    // The victim's handle with a descriptor of another folder: refused.
    assert_eq!(
        raw.register(1, victim.clone(), &[mine.as_fd()]),
        Some(Reply::Rejected(vec![(1, RejectReason::BadHandle)]))
    );
    // No descriptor at all: refused.
    assert_eq!(
        raw.register(2, victim.clone(), &[]),
        Some(Reply::Rejected(vec![(2, RejectReason::Malformed)]))
    );
    // A file instead of a folder: refused.
    let file = tmp.path().join("f");
    std::fs::write(&file, b"x").unwrap();
    let ffd =
        rustix::fs::open(&file, rustix::fs::OFlags::RDONLY, rustix::fs::Mode::empty()).unwrap();
    let fh = handle_of(ffd.as_fd()).unwrap();
    assert_eq!(
        raw.register(3, fh, &[ffd.as_fd()]),
        Some(Reply::Rejected(vec![(3, RejectReason::NotDirectory)]))
    );
    // Its own folder, honestly: accepted.
    let own = handle_of(mine.as_fd()).unwrap();
    assert_eq!(
        raw.register(4, own, &[mine.as_fd()]),
        Some(Reply::Registered(vec![4]))
    );
    // The victim's folder changes: this client hears nothing; its own folder: id 4.
    svc.changed(&d[0]);
    svc.changed(&d[1]);
    assert_eq!(raw.recv(), Some(Reply::Changed(vec![4])));

    // Garbage ends the connection.
    raw.send(b"\x7fnot a message", &[]);
    assert_eq!(raw.recv(), None);
}

#[test]
fn version_mismatch_and_client_limits() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("w.sock");
    let _svc = Service::start(
        &sock,
        Limits {
            max_clients_per_uid: 1,
            ..limits()
        },
    );
    // Another version gets the service's hello, then the connection closes.
    let raw = Raw::connect(&sock, 999);
    assert_eq!(raw.recv(), None);
    std::thread::sleep(QUIET);

    let first = Connection::connect(&sock).unwrap();
    assert!(first.max_registrations > 0);
    match Connection::connect(&sock) {
        Err(ConnectError::Io(e)) => assert_eq!(e.kind(), std::io::ErrorKind::ConnectionRefused),
        other => panic!("second connection of the same user: {:?}", other.err()),
    }
}

#[test]
fn a_client_that_falls_behind_gets_lost() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("w.sock");
    let svc = Service::start(
        &sock,
        Limits {
            max_queue: 2,
            coalesce: Duration::from_millis(300),
            ..limits()
        },
    );
    let d = dirs(tmp.path(), &["a", "b", "c"]);
    let (w, rx) = watcher(&sock);
    assert!(w.add(d.clone()).unwrap().is_empty());
    std::thread::sleep(QUIET);
    for dir in &d {
        svc.changed(dir);
    }
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), WatchEvent::Lost);
    assert!(
        rx.recv_timeout(QUIET * 2).is_err(),
        "nothing but one 'lost'"
    );
}

#[test]
fn unsupported_file_systems_are_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("w.sock");
    let svc = Service::start(&sock, limits());
    svc.sender.refuse_watch(true);
    let d = dirs(tmp.path(), &["a"]);
    let (w, rx) = watcher(&sock);
    assert!(w.add(d.clone()).unwrap().is_empty());
    match rx.recv_timeout(WAIT).unwrap() {
        WatchEvent::NotWatched(p, why) => {
            assert_eq!(p, d[0]);
            assert!(why.contains("cannot be watched"), "{why}");
        }
        other => panic!("{other:?}"),
    }
    assert!(w.watched().is_empty());
}

#[test]
fn without_the_service_the_client_says_not_installed() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("nothing-here.sock");
    let err = Watcher::start(&missing, fast(), |_| {}).err().unwrap();
    assert!(matches!(err, ConnectError::NotInstalled(_)), "{err}");

    // A socket file left behind by a dead service.
    let stale = tmp.path().join("stale.sock");
    drop(std::os::unix::net::UnixListener::bind(&stale).unwrap());
    let err = Watcher::start(&stale, fast(), |_| {}).err().unwrap();
    assert!(matches!(err, ConnectError::NotInstalled(_)), "{err}");

    // A missing directory in the path.
    let err = Connection::connect(&tmp.path().join("no/dir.sock"))
        .err()
        .unwrap();
    assert!(matches!(err, ConnectError::NotInstalled(_)), "{err}");
}

#[test]
fn the_client_reconnects_and_registers_again() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("w.sock");
    let d = dirs(tmp.path(), &["a", "b"]);
    let svc = Service::start(&sock, limits());
    let (w, rx) = watcher(&sock);
    assert!(w.add(d.clone()).unwrap().is_empty());
    settle(&svc, &rx, &d[0]);

    drop(svc);
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), WatchEvent::Disconnected);
    assert!(!w.is_connected());
    // Folders added while disconnected are remembered.
    let late = dirs(tmp.path(), &["late"]);
    assert!(w.add(late.clone()).unwrap().is_empty());

    let svc = Service::start(&sock, limits());
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), WatchEvent::Connected);
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), WatchEvent::Lost);
    assert!(w.is_connected());
    for dir in [&d[1], &late[0]] {
        svc.changed(dir);
        assert_eq!(
            rx.recv_timeout(WAIT).unwrap(),
            WatchEvent::Changed(dir.clone())
        );
    }
    drop(w);
    drop(svc);
}

#[test]
fn many_registrations_in_batches() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("w.sock");
    let svc = Service::start(&sock, limits());
    let names: Vec<String> = (0..300).map(|i| format!("d{i}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let d = dirs(tmp.path(), &refs);
    let (w, rx) = watcher(&sock);
    assert!(w.add(d.clone()).unwrap().is_empty());
    settle(&svc, &rx, &d[299]);
    for dir in &d[..50] {
        svc.changed(dir);
    }
    let mut got: Vec<PathBuf> = (0..50)
        .map(|_| match rx.recv_timeout(WAIT).unwrap() {
            WatchEvent::Changed(p) => p,
            other => panic!("{other:?}"),
        })
        .collect();
    got.sort();
    let mut want = d[..50].to_vec();
    want.sort();
    assert_eq!(got, want);
}
