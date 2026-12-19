//! The app's side of the watcher (TRD 7.6, SEC-3).
//!
//! [`Watcher`] is what the app uses: it connects, registers directories by path (opening
//! each and computing its handle as the user), and calls back with
//! [`WatchEvent::Changed`] for a registered directory or [`WatchEvent::Lost`] when
//! everything must be re-read. If the connection breaks it reconnects in the background
//! with growing delays and registers everything again. [`Connection`] is the lower layer.
//!
//! Without the service, [`Watcher::start`] fails with [`ConnectError::NotInstalled`] and the
//! app keeps its rescans (7.6: the app is complete without the watcher).

use std::collections::HashMap;
use std::fmt;
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags, Shutdown, SocketAddrUnix, SocketFlags,
    SocketType,
};

use crate::handle;
use crate::protocol::{
    MAX_BATCH, MAX_IDS, MAX_MESSAGE, Registration, RejectReason, Reply, Request, VERSION,
};

/// Why a connection could not be made.
#[derive(Debug)]
pub enum ConnectError {
    /// Nothing listens at the socket path: the service is not installed or not running.
    NotInstalled(io::Error),
    /// The service speaks another protocol version.
    Version {
        service: u16,
    },
    Io(io::Error),
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectError::NotInstalled(e) => write!(f, "the watcher service is not running ({e})"),
            ConnectError::Version { service } => write!(
                f,
                "the watcher service speaks protocol {service}, this app {VERSION}"
            ),
            ConnectError::Io(e) => write!(f, "could not talk to the watcher service: {e}"),
        }
    }
}

impl std::error::Error for ConnectError {}

impl From<io::Error> for ConnectError {
    fn from(e: io::Error) -> Self {
        ConnectError::Io(e)
    }
}

/// One connection to the service. `register` and `unregister` may be called from any
/// thread while another thread blocks in `recv`.
pub struct Connection {
    fd: OwnedFd,
    send_lock: Mutex<()>,
    /// Limits the service announced.
    pub max_registrations: u32,
    pub max_queue: u32,
}

impl Connection {
    /// Connects and exchanges hellos (waiting at most five seconds for the answer).
    pub fn connect(socket: &Path) -> Result<Connection, ConnectError> {
        let fd = rustix::net::socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .map_err(io::Error::from)?;
        let addr = SocketAddrUnix::new(socket).map_err(io::Error::from)?;
        if let Err(e) = rustix::net::connect(&fd, &addr) {
            let e = io::Error::from(e);
            return Err(match e.raw_os_error() {
                Some(libc::ENOENT | libc::ECONNREFUSED | libc::ENOTDIR) => {
                    ConnectError::NotInstalled(e)
                }
                _ => ConnectError::Io(e),
            });
        }
        let mut conn = Connection {
            fd,
            send_lock: Mutex::new(()),
            max_registrations: 0,
            max_queue: 0,
        };
        conn.send(&Request::Hello { version: VERSION }, &[])?;
        let mut pfd = [PollFd::new(&conn.fd, PollFlags::IN)];
        let ts = Timespec {
            tv_sec: 5,
            tv_nsec: 0,
        };
        if poll(&mut pfd, Some(&ts)).map_err(io::Error::from)? == 0 {
            return Err(ConnectError::Io(io::Error::new(
                io::ErrorKind::TimedOut,
                "no answer from the watcher service",
            )));
        }
        // A service that refuses the client (limits) closes without reading the hello,
        // which arrives here as a reset.
        let first = match conn.recv() {
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => None,
            other => other?,
        };
        match first {
            Some(Reply::Hello {
                version,
                max_registrations,
                max_queue,
            }) => {
                if version != VERSION {
                    return Err(ConnectError::Version { service: version });
                }
                conn.max_registrations = max_registrations;
                conn.max_queue = max_queue;
                Ok(conn)
            }
            Some(_) => Err(ConnectError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected first message from the watcher service",
            ))),
            None => Err(ConnectError::Io(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                "the watcher service closed the connection (client limit?)",
            ))),
        }
    }

    fn send(&self, req: &Request, fds: &[BorrowedFd<'_>]) -> io::Result<()> {
        let bytes = req.encode();
        let mut space = [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_BATCH))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        if !fds.is_empty() && !control.push(SendAncillaryMessage::ScmRights(fds)) {
            return Err(io::Error::other("too many descriptors for one message"));
        }
        let _guard = self.send_lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match rustix::net::sendmsg(
                &self.fd,
                &[IoSlice::new(&bytes)],
                &mut control,
                SendFlags::NOSIGNAL,
            ) {
                Ok(_) => return Ok(()),
                Err(rustix::io::Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Registers directories under the given ids. Each is opened and its handle computed
    /// here, as the calling user. Returns the directories that failed locally (cannot be
    /// opened, no file handles on that file system); the service answers the rest with
    /// [`Reply::Registered`] or [`Reply::Rejected`]. Sends in batches of [`MAX_BATCH`].
    pub fn register(&self, dirs: &[(u32, &Path)]) -> io::Result<Vec<(u32, io::Error)>> {
        let mut failed = Vec::new();
        let mut regs = Vec::with_capacity(MAX_BATCH);
        let mut fds: Vec<OwnedFd> = Vec::with_capacity(MAX_BATCH);
        for (i, &(id, path)) in dirs.iter().enumerate() {
            match handle::open_dir(path).and_then(|fd| Ok((handle::handle_of(fd.as_fd())?, fd))) {
                Ok((h, fd)) => {
                    regs.push(Registration { id, handle: h });
                    fds.push(fd);
                }
                Err(e) => failed.push((id, e)),
            }
            if regs.len() == MAX_BATCH || (i + 1 == dirs.len() && !regs.is_empty()) {
                let borrowed: Vec<BorrowedFd<'_>> = fds.iter().map(|f| f.as_fd()).collect();
                self.send(&Request::Register(std::mem::take(&mut regs)), &borrowed)?;
                drop(borrowed);
                fds.clear();
            }
        }
        Ok(failed)
    }

    pub fn unregister(&self, ids: &[u32]) -> io::Result<()> {
        for chunk in ids.chunks(MAX_IDS) {
            self.send(&Request::Unregister(chunk.to_vec()), &[])?;
        }
        Ok(())
    }

    /// Waits for the next message. `None` when the service closed the connection.
    pub fn recv(&self) -> io::Result<Option<Reply>> {
        let mut buf = vec![0u8; MAX_MESSAGE + 1];
        let mut space = [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(4))];
        loop {
            let mut control = RecvAncillaryBuffer::new(&mut space);
            let msg = match rustix::net::recvmsg(
                &self.fd,
                &mut [IoSliceMut::new(&mut buf)],
                &mut control,
                RecvFlags::CMSG_CLOEXEC,
            ) {
                Ok(m) => m,
                Err(rustix::io::Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            };
            // The service never sends descriptors; close any that arrive.
            for m in control.drain() {
                if let RecvAncillaryMessage::ScmRights(it) = m {
                    it.for_each(drop);
                }
            }
            if msg.bytes == 0 {
                return Ok(None);
            }
            if msg
                .flags
                .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "oversized message",
                ));
            }
            return Reply::decode(&buf[..msg.bytes])
                .map(Some)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e));
        }
    }

    /// Unblocks a thread waiting in [`Connection::recv`] (it then returns `None`).
    pub fn shutdown(&self) {
        let _ = rustix::net::shutdown(&self.fd, Shutdown::Both);
    }
}

/// What a [`Watcher`] reports, on its own thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchEvent {
    /// This registered directory changed: re-read it.
    Changed(PathBuf),
    /// Changes were lost (or the connection was re-established): re-read everything.
    Lost,
    /// The connection broke; changes are not reported until [`WatchEvent::Connected`].
    /// Reconnection is attempted in the background.
    Disconnected,
    /// Connected again; a [`WatchEvent::Lost`] follows once everything is re-registered.
    Connected,
    /// The service will not watch this directory (the reason is in the text); it was
    /// dropped from the watched set. The app keeps rescanning it as before.
    NotWatched(PathBuf, String),
}

/// Reconnection delays of a [`Watcher`].
#[derive(Clone, Debug)]
pub struct WatcherOptions {
    pub min_backoff: Duration,
    pub max_backoff: Duration,
}

impl Default for WatcherOptions {
    fn default() -> Self {
        WatcherOptions {
            min_backoff: Duration::from_millis(500),
            max_backoff: Duration::from_secs(30),
        }
    }
}

type Callback = Box<dyn Fn(WatchEvent) + Send + Sync>;

struct State {
    conn: Option<Arc<Connection>>,
    by_path: HashMap<PathBuf, u32>,
    by_id: HashMap<u32, PathBuf>,
    next_id: u32,
}

struct Shared {
    socket: PathBuf,
    opts: WatcherOptions,
    state: Mutex<State>,
    wake: Condvar,
    stop: AtomicBool,
    callback: Callback,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn forget(&self, ids: &[u32]) -> Vec<PathBuf> {
        let mut st = self.lock();
        ids.iter()
            .filter_map(|id| {
                let p = st.by_id.remove(id)?;
                st.by_path.remove(&p);
                Some(p)
            })
            .collect()
    }

    fn dispatch(&self, reply: Reply) {
        match reply {
            Reply::Changed(ids) => {
                let paths: Vec<PathBuf> = {
                    let st = self.lock();
                    ids.iter()
                        .filter_map(|id| st.by_id.get(id).cloned())
                        .collect()
                };
                for p in paths {
                    (self.callback)(WatchEvent::Changed(p));
                }
            }
            Reply::Lost => (self.callback)(WatchEvent::Lost),
            Reply::Rejected(items) => {
                for (id, why) in items {
                    // A duplicate means a re-registration raced with `add`: still watched.
                    if why == RejectReason::DuplicateId {
                        continue;
                    }
                    for p in self.forget(&[id]) {
                        (self.callback)(WatchEvent::NotWatched(p, why.to_string()));
                    }
                }
            }
            Reply::Registered(_) | Reply::Hello { .. } => {}
        }
    }

    /// Registers on `conn`, reporting local failures as `NotWatched`.
    fn register_on(&self, conn: &Connection, items: &[(u32, PathBuf)]) -> io::Result<()> {
        let refs: Vec<(u32, &Path)> = items.iter().map(|(id, p)| (*id, p.as_path())).collect();
        let failed = conn.register(&refs)?;
        let ids: Vec<u32> = failed.iter().map(|(id, _)| *id).collect();
        let paths = self.forget(&ids);
        for (p, (_, e)) in paths.into_iter().zip(failed) {
            (self.callback)(WatchEvent::NotWatched(p, e.to_string()));
        }
        Ok(())
    }
}

/// A connection to the service that survives restarts of the service.
pub struct Watcher {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Watcher {
    /// Connects to the service at `socket` (normally [`crate::protocol::DEFAULT_SOCKET`])
    /// and starts the thread that calls `callback`. Fails with
    /// [`ConnectError::NotInstalled`] if no service is running: the app then keeps its
    /// rescans and may try again later.
    pub fn start(
        socket: impl Into<PathBuf>,
        opts: WatcherOptions,
        callback: impl Fn(WatchEvent) + Send + Sync + 'static,
    ) -> Result<Watcher, ConnectError> {
        let socket = socket.into();
        let conn = Arc::new(Connection::connect(&socket)?);
        let shared = Arc::new(Shared {
            socket,
            opts,
            state: Mutex::new(State {
                conn: Some(conn),
                by_path: HashMap::new(),
                by_id: HashMap::new(),
                next_id: 1,
            }),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            callback: Box::new(callback),
        });
        let s = shared.clone();
        let thread = std::thread::Builder::new()
            .name("everyfile-watch-client".into())
            .spawn(move || run(s))
            .map_err(ConnectError::Io)?;
        Ok(Watcher {
            shared,
            thread: Some(thread),
        })
    }

    /// Starts watching these directories (already watched ones are skipped). Blocks while
    /// it opens each one and sends the registrations, so call it off the UI thread;
    /// registering a few hundred thousand directories takes seconds. Returns those that
    /// could not be registered locally (and are therefore not watched). While disconnected
    /// they are remembered and registered on reconnection.
    pub fn add(
        &self,
        dirs: impl IntoIterator<Item = PathBuf>,
    ) -> io::Result<Vec<(PathBuf, io::Error)>> {
        let (conn, items) = {
            let mut st = self.shared.lock();
            let mut items = Vec::new();
            for p in dirs {
                if st.by_path.contains_key(&p) {
                    continue;
                }
                let mut id = st.next_id;
                while id == 0 || st.by_id.contains_key(&id) {
                    id = id.wrapping_add(1);
                }
                st.next_id = id.wrapping_add(1);
                st.by_path.insert(p.clone(), id);
                st.by_id.insert(id, p.clone());
                items.push((id, p));
            }
            (st.conn.clone(), items)
        };
        let Some(conn) = conn else {
            return Ok(Vec::new());
        };
        let refs: Vec<(u32, &Path)> = items.iter().map(|(id, p)| (*id, p.as_path())).collect();
        let failed = match conn.register(&refs) {
            Ok(f) => f,
            // The connection broke; the reader thread reconnects and registers everything.
            Err(_) => return Ok(Vec::new()),
        };
        let ids: Vec<u32> = failed.iter().map(|(id, _)| *id).collect();
        let paths = self.shared.forget(&ids);
        Ok(paths
            .into_iter()
            .zip(failed.into_iter().map(|(_, e)| e))
            .collect())
    }

    /// Stops watching these directories.
    pub fn remove<'a>(&self, dirs: impl IntoIterator<Item = &'a Path>) {
        let (conn, ids) = {
            let mut st = self.shared.lock();
            let ids: Vec<u32> = dirs
                .into_iter()
                .filter_map(|p| {
                    let id = st.by_path.remove(p)?;
                    st.by_id.remove(&id);
                    Some(id)
                })
                .collect();
            (st.conn.clone(), ids)
        };
        if let Some(conn) = conn
            && !ids.is_empty()
        {
            let _ = conn.unregister(&ids);
        }
    }

    /// The directories currently registered (or to be registered on reconnection).
    pub fn watched(&self) -> Vec<PathBuf> {
        self.shared.lock().by_path.keys().cloned().collect()
    }

    pub fn is_connected(&self) -> bool {
        self.shared.lock().conn.is_some()
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(c) = self.shared.lock().conn.clone() {
            c.shutdown();
        }
        self.shared.wake.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(shared: Arc<Shared>) {
    let mut backoff = shared.opts.min_backoff;
    while !shared.stop.load(Ordering::Relaxed) {
        let conn = shared.lock().conn.clone();
        match conn {
            Some(c) => match c.recv() {
                Ok(Some(reply)) => shared.dispatch(reply),
                Ok(None) | Err(_) => {
                    shared.lock().conn = None;
                    if shared.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    (shared.callback)(WatchEvent::Disconnected);
                }
            },
            None => {
                {
                    let st = shared.lock();
                    let _ = shared
                        .wake
                        .wait_timeout_while(st, backoff, |_| !shared.stop.load(Ordering::Relaxed));
                }
                if shared.stop.load(Ordering::Relaxed) {
                    break;
                }
                match Connection::connect(&shared.socket) {
                    Ok(c) => {
                        backoff = shared.opts.min_backoff;
                        let c = Arc::new(c);
                        let items: Vec<(u32, PathBuf)> = {
                            let mut st = shared.lock();
                            st.conn = Some(c.clone());
                            st.by_id.iter().map(|(id, p)| (*id, p.clone())).collect()
                        };
                        (shared.callback)(WatchEvent::Connected);
                        // Registering on another thread keeps this one reading replies, so
                        // neither side can stall on a full socket buffer.
                        let s = shared.clone();
                        let spawned = std::thread::Builder::new()
                            .name("everyfile-watch-register".into())
                            .spawn(move || {
                                if s.register_on(&c, &items).is_ok() {
                                    (s.callback)(WatchEvent::Lost);
                                }
                            });
                        if spawned.is_err() {
                            (shared.callback)(WatchEvent::Lost);
                        }
                    }
                    Err(_) => backoff = (backoff * 2).min(shared.opts.max_backoff),
                }
            }
        }
    }
}
