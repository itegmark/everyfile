//! The privileged service (TRD 7.6, SEC-3, SEC-5, R8).
//!
//! Pieces, each testable on its own:
//! - [`EventSource`]: where "directory with this handle changed" comes from. [`Fanotify`] is
//!   the real one (`FAN_MARK_FILESYSTEM`, `FAN_REPORT_DFID_NAME`, needs `CAP_SYS_ADMIN`);
//!   [`ChannelSource`] is fed by hand, for tests.
//! - [`parse_events`]: decodes fanotify's records into directory handles. File names in the
//!   records are skipped without being read.
//! - [`Router`]: which client registered which handle, bounded per-client queues, "lost".
//!   No I/O, so the security rules are unit-tested with fake peers.
//! - [`Server`]: one thread, one `poll` loop over the listening socket, the event source and
//!   every client. It never blocks on a client: a client that does not read gets "lost".
//!
//! Security rules (SEC-3):
//! - names and paths never leave the service; the service never even builds one;
//! - a registration must come with an open descriptor of the directory, and the handle the
//!   service computes from that descriptor must equal the one the client sent, so a client
//!   can only register directories it could open itself;
//! - events are routed by exact handle (file system id, handle type, bytes) to the clients
//!   that registered that handle, under the ids those clients chose; a client never sees
//!   another client's registrations or ids;
//! - peers are identified with `SO_PEERCRED`; clients per user, registrations per client and
//!   in total, and each client's queue are bounded.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::io::{self, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendFlags,
    SocketAddrUnix, SocketFlags, SocketType,
};

use crate::handle;
use crate::protocol::{
    FileHandle, MAX_BATCH, MAX_HANDLE, MAX_IDS, MAX_MESSAGE, RejectReason, Reply, Request, VERSION,
};

/// Resource bounds (SEC-3). The defaults suit a desktop: the app registers every indexed
/// directory, a few hundred thousand on a large disk.
#[derive(Clone, Debug)]
pub struct Limits {
    pub max_clients: usize,
    pub max_clients_per_uid: usize,
    /// Registrations per connection.
    pub max_registrations: usize,
    /// Registrations over all connections.
    pub max_total_registrations: usize,
    /// Changed directories waiting to be sent to one client; one more and the client gets
    /// [`Reply::Lost`] instead.
    pub max_queue: usize,
    /// How long changes are gathered before they are sent.
    pub coalesce: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_clients: 64,
            max_clients_per_uid: 8,
            max_registrations: 1_000_000,
            max_total_registrations: 4_000_000,
            max_queue: 65_536,
            coalesce: Duration::from_millis(50),
        }
    }
}

/// What an event source reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceEvent {
    /// Something changed in, or happened to, the directory with this handle.
    Dir(FileHandle),
    /// The source lost events; every client must rescan.
    Overflow,
}

/// A source of directory events that `poll` can wait on.
pub trait EventSource {
    /// Becomes readable when [`EventSource::read`] has something.
    fn fd(&self) -> BorrowedFd<'_>;
    /// Appends what is available without blocking.
    fn read(&mut self, out: &mut Vec<SourceEvent>) -> io::Result<()>;
    /// Makes sure the file system holding `dir` is watched (repeating it is harmless).
    fn watch(&mut self, dir: BorrowedFd<'_>) -> io::Result<()>;
}

// ---------------------------------------------------------------------------------------
// fanotify
// ---------------------------------------------------------------------------------------

/// Directory-entry and directory events, reported with the directory's handle:
/// entries created, deleted, moved in or out, files closed after writing, attribute
/// changes (`touch`, `chmod`), and the directory itself deleted or moved. `FAN_MODIFY` is
/// left out on purpose: it fires on every write; the size is caught at close instead.
pub const EVENT_MASK: u64 = libc::FAN_CREATE
    | libc::FAN_DELETE
    | libc::FAN_MOVED_FROM
    | libc::FAN_MOVED_TO
    | libc::FAN_CLOSE_WRITE
    | libc::FAN_ATTRIB
    | libc::FAN_DELETE_SELF
    | libc::FAN_MOVE_SELF
    | libc::FAN_ONDIR;

/// The real event source: one fanotify group in notification class, reporting directory
/// file handles (`FAN_REPORT_DFID_NAME`, Linux 5.9 or later), with file system marks.
pub struct Fanotify {
    fd: OwnedFd,
    buf: Vec<u64>,
}

impl Fanotify {
    /// Fails with `EPERM` without `CAP_SYS_ADMIN` only when marking; check the capability
    /// before (the binary does).
    pub fn new() -> io::Result<Fanotify> {
        let flags = libc::FAN_CLASS_NOTIF
            | libc::FAN_CLOEXEC
            | libc::FAN_NONBLOCK
            | libc::FAN_REPORT_DFID_NAME;
        let event_flags = (libc::O_RDONLY | libc::O_CLOEXEC | libc::O_LARGEFILE) as libc::c_uint;
        // SAFETY: plain system call with integer arguments.
        let fd = unsafe { libc::fanotify_init(flags, event_flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Fanotify {
            // SAFETY: `fd` was just returned by the kernel and is owned by nobody else.
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
            buf: vec![0u64; 64 * 1024 / 8],
        })
    }
}

impl EventSource for Fanotify {
    fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    fn read(&mut self, out: &mut Vec<SourceEvent>) -> io::Result<()> {
        let mut fds = Vec::new();
        // A bounded number of reads per call, so clients are served during event storms.
        for _ in 0..16 {
            let bytes: &mut [u8] = bytemuck_bytes(&mut self.buf);
            match rustix::io::read(&self.fd, bytes) {
                Ok(0) => break,
                Ok(n) => {
                    let bytes: &[u8] = &bytemuck_bytes(&mut self.buf)[..n];
                    parse_events(bytes, out, &mut fds);
                    for fd in fds.drain(..) {
                        // SAFETY: the kernel handed us this descriptor in the event; nobody
                        // else owns it. With FID reporting there should be none.
                        drop(unsafe { OwnedFd::from_raw_fd(fd) });
                    }
                }
                Err(rustix::io::Errno::AGAIN) => break,
                Err(rustix::io::Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    fn watch(&mut self, dir: BorrowedFd<'_>) -> io::Result<()> {
        match self.mark(dir) {
            // The kernel wants read permission on the marked object, and the service holds
            // no DAC override (SEC-5), so a private folder (a 0700 or 0750 home) is refused.
            // A file system mark covers the whole file system, so mark it through one of its
            // mount points that the service can read. Mount points come from the kernel's
            // mount table, never from the client.
            Err(e) if e.raw_os_error() == Some(libc::EACCES) => {
                let dev = handle::dev_of(dir)?;
                for mp in mount_points_of(dev, &std::fs::read_to_string("/proc/self/mountinfo")?) {
                    let Ok(fd) = rustix::fs::open(
                        &mp,
                        rustix::fs::OFlags::RDONLY
                            | rustix::fs::OFlags::DIRECTORY
                            | rustix::fs::OFlags::CLOEXEC,
                        rustix::fs::Mode::empty(),
                    ) else {
                        continue;
                    };
                    if handle::dev_of(fd.as_fd()).ok() == Some(dev) && self.mark(fd.as_fd()).is_ok()
                    {
                        return Ok(());
                    }
                }
                Err(e)
            }
            r => r,
        }
    }
}

impl Fanotify {
    fn mark(&self, dir: BorrowedFd<'_>) -> io::Result<()> {
        // SAFETY: plain system call; a null path means "the object `dir` refers to".
        let rc = unsafe {
            libc::fanotify_mark(
                self.fd.as_raw_fd(),
                libc::FAN_MARK_ADD | libc::FAN_MARK_FILESYSTEM,
                EVENT_MASK,
                dir.as_raw_fd(),
                std::ptr::null(),
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Mount points, from a `/proc/self/mountinfo` text, of the file system with device
/// `(major, minor)`; mounts of the file system's root first.
pub fn mount_points_of(dev: (u32, u32), mountinfo: &str) -> Vec<PathBuf> {
    let mut found: Vec<(bool, PathBuf)> = mountinfo
        .lines()
        .filter_map(|line| {
            let mut f = line.split(' ');
            let (_id, _parent, devno, root, point) =
                (f.next()?, f.next()?, f.next()?, f.next()?, f.next()?);
            let (maj, min) = devno.split_once(':')?;
            ((maj.parse().ok()?, min.parse().ok()?) == dev).then(|| {
                (
                    root != "/",
                    PathBuf::from(OsString::from_vec(unescape(point))),
                )
            })
        })
        .collect();
    found.sort_by_key(|(not_root, _)| *not_root);
    found.into_iter().map(|(_, p)| p).collect()
}

/// Undoes mountinfo's octal escapes (`\040` for a space, and so on).
fn unescape(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    let octal = |d: &[u8]| -> Option<u8> {
        d.iter()
            .try_fold(0u16, |acc, &c| match c {
                b'0'..=b'7' => Some(acc * 8 + u16::from(c - b'0')),
                _ => None,
            })
            .and_then(|v| u8::try_from(v).ok())
    };
    while i < b.len() {
        if b[i] == b'\\'
            && let Some(v) = b.get(i + 1..i + 4).and_then(octal)
        {
            out.push(v);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

fn bytemuck_bytes(buf: &mut [u64]) -> &mut [u8] {
    // SAFETY: any bytes are valid `u8`s; the length covers exactly the same memory.
    unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<u8>(), buf.len() * 8) }
}

const METADATA_LEN: usize = 24;
const INFO_HEADER_LEN: usize = 4;
const FSID_LEN: usize = 8;
const FILE_HANDLE_HEADER_LEN: usize = 8;

fn ne_u16(b: &[u8], at: usize) -> u16 {
    u16::from_ne_bytes([b[at], b[at + 1]])
}
fn ne_u32(b: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes(b[at..at + 4].try_into().unwrap())
}

/// Decodes a buffer read from a fanotify descriptor. Each record with a directory handle
/// (`DFID_NAME`, `DFID`, or the old and new directory of `FAN_RENAME`) becomes a
/// [`SourceEvent::Dir`]; a queue overflow becomes [`SourceEvent::Overflow`]. The name that
/// follows a handle is never looked at. Any descriptor an event carries is added to `fds`
/// for the caller to close. A malformed record ends parsing of the buffer.
pub fn parse_events(buf: &[u8], out: &mut Vec<SourceEvent>, fds: &mut Vec<RawFd>) {
    let mut at = 0usize;
    while buf.len() - at >= METADATA_LEN {
        let ev = &buf[at..];
        let event_len = ne_u32(ev, 0) as usize;
        let vers = ev[4];
        let metadata_len = ne_u16(ev, 6) as usize;
        let mask = u64::from_ne_bytes(ev[8..16].try_into().unwrap());
        let fd = i32::from_ne_bytes(ev[16..20].try_into().unwrap());
        if event_len < METADATA_LEN
            || event_len > ev.len()
            || metadata_len < METADATA_LEN
            || metadata_len > event_len
        {
            return;
        }
        if fd >= 0 {
            fds.push(fd);
        }
        if vers != libc::FANOTIFY_METADATA_VERSION {
            at += event_len;
            continue;
        }
        if mask & libc::FAN_Q_OVERFLOW != 0 {
            out.push(SourceEvent::Overflow);
        }
        let ev = &ev[..event_len];
        let mut info = metadata_len;
        while ev.len() - info >= INFO_HEADER_LEN {
            let info_type = ev[info];
            let len = ne_u16(ev, info + 2) as usize;
            if len < INFO_HEADER_LEN || len > ev.len() - info {
                break;
            }
            let rec = &ev[info..info + len];
            if matches!(
                info_type,
                libc::FAN_EVENT_INFO_TYPE_DFID_NAME
                    | libc::FAN_EVENT_INFO_TYPE_DFID
                    | libc::FAN_EVENT_INFO_TYPE_OLD_DFID_NAME
                    | libc::FAN_EVENT_INFO_TYPE_NEW_DFID_NAME
            ) && let Some(h) = handle_in_record(rec)
            {
                out.push(SourceEvent::Dir(h));
            }
            info += len;
        }
        at += event_len;
    }
}

/// The fsid and `struct file_handle` at the start of a `fanotify_event_info_fid` record.
fn handle_in_record(rec: &[u8]) -> Option<FileHandle> {
    let fh = INFO_HEADER_LEN + FSID_LEN;
    if rec.len() < fh + FILE_HANDLE_HEADER_LEN {
        return None;
    }
    let fsid: [u8; 8] = rec[INFO_HEADER_LEN..fh].try_into().ok()?;
    let handle_bytes = ne_u32(rec, fh) as usize;
    let handle_type = i32::from_ne_bytes(rec[fh + 4..fh + 8].try_into().ok()?);
    let start = fh + FILE_HANDLE_HEADER_LEN;
    if handle_bytes == 0 || handle_bytes > MAX_HANDLE || rec.len() - start < handle_bytes {
        return None;
    }
    Some(FileHandle {
        fsid,
        handle_type,
        bytes: rec[start..start + handle_bytes].into(),
    })
}

// ---------------------------------------------------------------------------------------
// A hand-fed source, for tests (of this crate and of the app)
// ---------------------------------------------------------------------------------------

/// An [`EventSource`] fed through a [`ChannelSender`]. Marks always succeed unless refused
/// with [`ChannelSender::refuse_watch`].
pub struct ChannelSource {
    wake: UnixStream,
    shared: Arc<ChannelShared>,
}

/// The sending side of a [`ChannelSource`].
#[derive(Clone)]
pub struct ChannelSender {
    wake: Arc<UnixStream>,
    shared: Arc<ChannelShared>,
}

#[derive(Default)]
struct ChannelShared {
    queue: Mutex<VecDeque<SourceEvent>>,
    refuse: AtomicBool,
    watched: Mutex<Vec<[u8; 8]>>,
}

/// A connected [`ChannelSource`] and [`ChannelSender`].
pub fn channel_source() -> io::Result<(ChannelSource, ChannelSender)> {
    let (a, b) = UnixStream::pair()?;
    a.set_nonblocking(true)?;
    b.set_nonblocking(true)?;
    let shared = Arc::new(ChannelShared::default());
    Ok((
        ChannelSource {
            wake: a,
            shared: shared.clone(),
        },
        ChannelSender {
            wake: Arc::new(b),
            shared,
        },
    ))
}

impl ChannelSender {
    pub fn send(&self, ev: SourceEvent) {
        self.shared
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(ev);
        // A full wake-up buffer already guarantees a wake-up.
        let _ = (&*self.wake).write(&[1]);
    }

    /// Makes later [`EventSource::watch`] calls fail, as on a file system fanotify cannot mark.
    pub fn refuse_watch(&self, refuse: bool) {
        self.shared.refuse.store(refuse, Ordering::Relaxed);
    }

    /// The file system ids marked so far.
    pub fn watched(&self) -> Vec<[u8; 8]> {
        self.shared
            .watched
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl EventSource for ChannelSource {
    fn fd(&self) -> BorrowedFd<'_> {
        self.wake.as_fd()
    }

    fn read(&mut self, out: &mut Vec<SourceEvent>) -> io::Result<()> {
        let mut sink = [0u8; 256];
        loop {
            match (&self.wake).read(&mut sink) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        out.extend(
            self.shared
                .queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain(..),
        );
        Ok(())
    }

    fn watch(&mut self, dir: BorrowedFd<'_>) -> io::Result<()> {
        if self.shared.refuse.load(Ordering::Relaxed) {
            return Err(io::Error::from_raw_os_error(libc::EXDEV));
        }
        let fsid = handle::fsid_of(dir)?;
        let mut w = self
            .shared
            .watched
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !w.contains(&fsid) {
            w.push(fsid);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------
// Routing
// ---------------------------------------------------------------------------------------

/// Identifies one connection inside the service.
pub type ClientId = u64;

struct Client {
    uid: u32,
    regs: HashMap<u32, FileHandle>,
    pending: Vec<u32>,
    pending_set: HashSet<u32>,
    lost: bool,
}

/// Who registered what, and what each client has yet to be told. Pure logic, no I/O.
pub struct Router {
    limits: Limits,
    clients: HashMap<ClientId, Client>,
    watchers: HashMap<FileHandle, Vec<(ClientId, u32)>>,
    per_uid: HashMap<u32, usize>,
    total: usize,
}

impl Router {
    pub fn new(limits: Limits) -> Router {
        Router {
            limits,
            clients: HashMap::new(),
            watchers: HashMap::new(),
            per_uid: HashMap::new(),
            total: 0,
        }
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Admits a connection from user `uid` (from `SO_PEERCRED`); false if a client limit
    /// is reached.
    pub fn add_client(&mut self, id: ClientId, uid: u32) -> bool {
        let n = self.per_uid.get(&uid).copied().unwrap_or(0);
        if self.clients.len() >= self.limits.max_clients
            || n >= self.limits.max_clients_per_uid
            || self.clients.contains_key(&id)
        {
            return false;
        }
        self.per_uid.insert(uid, n + 1);
        self.clients.insert(
            id,
            Client {
                uid,
                regs: HashMap::new(),
                pending: Vec::new(),
                pending_set: HashSet::new(),
                lost: false,
            },
        );
        true
    }

    pub fn remove_client(&mut self, id: ClientId) {
        let Some(c) = self.clients.remove(&id) else {
            return;
        };
        if let Some(n) = self.per_uid.get_mut(&c.uid) {
            *n -= 1;
            if *n == 0 {
                self.per_uid.remove(&c.uid);
            }
        }
        for (reg, h) in c.regs {
            self.unlink(&h, id, reg);
        }
    }

    fn unlink(&mut self, h: &FileHandle, client: ClientId, reg: u32) {
        if let Some(list) = self.watchers.get_mut(h) {
            list.retain(|&(c, r)| !(c == client && r == reg));
            if list.is_empty() {
                self.watchers.remove(h);
            }
        }
        self.total -= 1;
    }

    /// Registers a handle the caller has verified against the client's descriptor.
    pub fn register(
        &mut self,
        client: ClientId,
        reg: u32,
        handle: FileHandle,
    ) -> Result<(), RejectReason> {
        let Some(c) = self.clients.get_mut(&client) else {
            return Err(RejectReason::Malformed);
        };
        if c.regs.contains_key(&reg) {
            return Err(RejectReason::DuplicateId);
        }
        if c.regs.len() >= self.limits.max_registrations
            || self.total >= self.limits.max_total_registrations
        {
            return Err(RejectReason::Limit);
        }
        c.regs.insert(reg, handle.clone());
        self.watchers.entry(handle).or_default().push((client, reg));
        self.total += 1;
        Ok(())
    }

    pub fn unregister(&mut self, client: ClientId, reg: u32) {
        let Some(c) = self.clients.get_mut(&client) else {
            return;
        };
        let Some(h) = c.regs.remove(&reg) else {
            return;
        };
        if c.pending_set.remove(&reg) {
            c.pending.retain(|&r| r != reg);
        }
        self.unlink(&h, client, reg);
    }

    pub fn registrations(&self, client: ClientId) -> usize {
        self.clients.get(&client).map_or(0, |c| c.regs.len())
    }

    pub fn total_registrations(&self) -> usize {
        self.total
    }

    /// Queues an event for exactly the clients that registered its handle.
    pub fn dispatch(&mut self, ev: &SourceEvent) {
        match ev {
            SourceEvent::Overflow => {
                for c in self.clients.values_mut() {
                    c.mark_lost();
                }
            }
            SourceEvent::Dir(h) => {
                let Some(list) = self.watchers.get(h) else {
                    return;
                };
                for &(client, reg) in list {
                    if let Some(c) = self.clients.get_mut(&client) {
                        c.push(reg, self.limits.max_queue);
                    }
                }
            }
        }
    }

    pub fn has_output(&self, client: ClientId) -> bool {
        self.clients
            .get(&client)
            .is_some_and(|c| c.lost || !c.pending.is_empty())
    }

    /// The next message for a client: [`Reply::Lost`] first if events were lost, then
    /// changed ids in batches of at most [`MAX_IDS`].
    pub fn next_output(&mut self, client: ClientId) -> Option<Reply> {
        let c = self.clients.get_mut(&client)?;
        if c.lost {
            c.lost = false;
            return Some(Reply::Lost);
        }
        if c.pending.is_empty() {
            return None;
        }
        let n = c.pending.len().min(MAX_IDS);
        let ids: Vec<u32> = c.pending.drain(..n).collect();
        for id in &ids {
            c.pending_set.remove(id);
        }
        Some(Reply::Changed(ids))
    }
}

impl Client {
    fn mark_lost(&mut self) {
        self.lost = true;
        self.pending.clear();
        self.pending_set.clear();
    }

    fn push(&mut self, reg: u32, max_queue: usize) {
        if self.lost || self.pending_set.contains(&reg) {
            return;
        }
        if self.pending.len() >= max_queue {
            self.mark_lost();
            return;
        }
        self.pending.push(reg);
        self.pending_set.insert(reg);
    }
}

// ---------------------------------------------------------------------------------------
// The server
// ---------------------------------------------------------------------------------------

/// Replies waiting per client before the service stops reading its requests.
const MAX_CONTROL: usize = 16;

/// Creates the listening socket at `path`: `SOCK_SEQPACKET`, mode 0666 so every local user
/// can connect (the directory controls who can reach it). A stale socket file is replaced.
pub fn bind(path: &Path) -> io::Result<OwnedFd> {
    let fd = rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    match std::fs::symlink_metadata(path) {
        Ok(m) if std::os::unix::fs::FileTypeExt::is_socket(&m.file_type()) => {
            std::fs::remove_file(path)?
        }
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "the socket path exists and is not a socket",
            ));
        }
        Err(_) => {}
    }
    rustix::net::bind(&fd, &SocketAddrUnix::new(path)?)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    rustix::net::listen(&fd, 64)?;
    Ok(fd)
}

struct Conn {
    fd: OwnedFd,
    uid: u32,
    pid: i32,
    hello: bool,
    out: VecDeque<Vec<u8>>,
    blocked: bool,
    close_when_flushed: bool,
}

/// The service: accepts clients, verifies registrations, routes events.
pub struct Server<S: EventSource> {
    listener: OwnedFd,
    source: S,
    router: Router,
    conns: HashMap<ClientId, Conn>,
    next_id: ClientId,
    flush_at: Option<Instant>,
    events: Vec<SourceEvent>,
}

/// What a step of the loop decided about a connection.
enum Fate {
    Keep,
    Drop(&'static str),
}

impl<S: EventSource> Server<S> {
    pub fn new(listener: OwnedFd, source: S, limits: Limits) -> Server<S> {
        Server {
            listener,
            source,
            router: Router::new(limits),
            conns: HashMap::new(),
            next_id: 1,
            flush_at: None,
            events: Vec::new(),
        }
    }

    pub fn router(&self) -> &Router {
        &self.router
    }

    /// Serves until `stop` is set (checked at least every 100 ms).
    pub fn run(&mut self, stop: &AtomicBool) -> io::Result<()> {
        while !stop.load(Ordering::Relaxed) {
            self.step(Duration::from_millis(100))?;
        }
        Ok(())
    }

    /// One round of the loop: waits up to `max_wait` for something to do, then does it.
    pub fn step(&mut self, max_wait: Duration) -> io::Result<()> {
        let now = Instant::now();
        let wait = match self.flush_at {
            Some(t) => t.saturating_duration_since(now).min(max_wait),
            None => max_wait,
        };
        let ids: Vec<ClientId> = self.conns.keys().copied().collect();
        let ready: Vec<PollFlags>;
        let (listen_ready, source_ready) = {
            let mut fds = Vec::with_capacity(2 + ids.len());
            fds.push(PollFd::new(&self.listener, PollFlags::IN));
            fds.push(PollFd::from_borrowed_fd(self.source.fd(), PollFlags::IN));
            for id in &ids {
                let c = &self.conns[id];
                let mut flags = PollFlags::empty();
                if c.out.len() < MAX_CONTROL && !c.close_when_flushed {
                    flags |= PollFlags::IN;
                }
                if c.blocked {
                    flags |= PollFlags::OUT;
                }
                fds.push(PollFd::new(&c.fd, flags));
            }
            let ts = Timespec {
                tv_sec: wait.as_secs() as _,
                tv_nsec: wait.subsec_nanos() as _,
            };
            match poll(&mut fds, Some(&ts)) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
            ready = fds[2..].iter().map(|f| f.revents()).collect();
            (!fds[0].revents().is_empty(), !fds[1].revents().is_empty())
        };

        // Requests first: a registration sent before a change must see that change.
        for (id, rev) in ids.iter().zip(ready) {
            let mut fate = Fate::Keep;
            if rev.intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR) {
                fate = self.on_readable(*id);
            }
            if matches!(fate, Fate::Keep) && rev.contains(PollFlags::OUT) {
                fate = self.flush(*id, true);
            }
            if let Fate::Drop(why) = fate {
                self.disconnect(*id, why);
            }
        }
        if source_ready {
            self.events.clear();
            self.source.read(&mut self.events)?;
            for ev in &self.events {
                self.router.dispatch(ev);
            }
            if !self.events.is_empty() && self.flush_at.is_none() {
                self.flush_at = Some(Instant::now() + self.router.limits.coalesce);
            }
        }
        if self.flush_at.is_some_and(|t| Instant::now() >= t) {
            self.flush_at = None;
            let ids: Vec<ClientId> = self.conns.keys().copied().collect();
            for id in ids {
                if self.router.has_output(id)
                    && let Fate::Drop(why) = self.flush(id, true)
                {
                    self.disconnect(id, why);
                }
            }
        }
        if listen_ready {
            self.accept();
        }
        Ok(())
    }

    fn accept(&mut self) {
        loop {
            let fd = match rustix::net::accept_with(
                &self.listener,
                SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            ) {
                Ok(fd) => fd,
                Err(rustix::io::Errno::AGAIN) => return,
                Err(rustix::io::Errno::INTR | rustix::io::Errno::CONNABORTED) => continue,
                Err(e) => {
                    eprintln!("everyfile-watchd: accept failed: {e}");
                    return;
                }
            };
            let Ok(cred) = rustix::net::sockopt::socket_peercred(&fd) else {
                continue;
            };
            let (uid, pid) = (cred.uid.as_raw(), cred.pid.as_raw_nonzero().get());
            let id = self.next_id;
            self.next_id += 1;
            if !self.router.add_client(id, uid) {
                eprintln!("everyfile-watchd: refused a client of uid {uid}: client limit");
                continue;
            }
            self.conns.insert(
                id,
                Conn {
                    fd,
                    uid,
                    pid,
                    hello: false,
                    out: VecDeque::new(),
                    blocked: false,
                    close_when_flushed: false,
                },
            );
        }
    }

    fn disconnect(&mut self, id: ClientId, why: &str) {
        if let Some(c) = self.conns.remove(&id)
            && why != "closed"
        {
            eprintln!(
                "everyfile-watchd: dropped client (uid {}, pid {}): {why}",
                c.uid, c.pid
            );
        }
        self.router.remove_client(id);
    }

    /// Reads and handles a few requests from one client.
    fn on_readable(&mut self, id: ClientId) -> Fate {
        let mut buf = vec![0u8; MAX_MESSAGE + 1];
        let mut space = [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_BATCH))];
        for _ in 0..8 {
            let Some(conn) = self.conns.get(&id) else {
                return Fate::Drop("gone");
            };
            if conn.out.len() >= MAX_CONTROL || conn.close_when_flushed {
                break;
            }
            let mut control = RecvAncillaryBuffer::new(&mut space);
            let res = rustix::net::recvmsg(
                &conn.fd,
                &mut [IoSliceMut::new(&mut buf)],
                &mut control,
                RecvFlags::DONTWAIT | RecvFlags::CMSG_CLOEXEC,
            );
            let msg = match res {
                Ok(m) => m,
                Err(rustix::io::Errno::AGAIN) => break,
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => return Fate::Drop("receive failed"),
            };
            // Take ownership of every passed descriptor first, so all are closed on return.
            let mut fds: Vec<OwnedFd> = Vec::new();
            for m in control.drain() {
                if let RecvAncillaryMessage::ScmRights(it) = m {
                    fds.extend(it);
                }
            }
            if msg.bytes == 0 {
                return Fate::Drop("closed");
            }
            if msg
                .flags
                .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
            {
                return Fate::Drop("oversized message");
            }
            let Ok(req) = Request::decode(&buf[..msg.bytes]) else {
                return Fate::Drop("malformed message");
            };
            if let Fate::Drop(why) = self.handle(id, req, fds) {
                return Fate::Drop(why);
            }
        }
        self.flush(id, false)
    }

    fn handle(&mut self, id: ClientId, req: Request, fds: Vec<OwnedFd>) -> Fate {
        let conn = self.conns.get_mut(&id).expect("caller checked");
        match req {
            Request::Hello { version } => {
                if conn.hello || !fds.is_empty() {
                    return Fate::Drop("unexpected hello");
                }
                conn.hello = true;
                let l = &self.router.limits;
                conn.out.push_back(
                    Reply::Hello {
                        version: VERSION,
                        max_registrations: l.max_registrations.min(u32::MAX as usize) as u32,
                        max_queue: l.max_queue.min(u32::MAX as usize) as u32,
                    }
                    .encode(),
                );
                if version != VERSION {
                    conn.close_when_flushed = true;
                }
                Fate::Keep
            }
            _ if !conn.hello => Fate::Drop("no hello"),
            Request::Unregister(regs) => {
                if !fds.is_empty() {
                    return Fate::Drop("descriptor with unregister");
                }
                for r in regs {
                    self.router.unregister(id, r);
                }
                Fate::Keep
            }
            Request::Register(regs) => {
                let mut ok = Vec::new();
                let mut bad = Vec::new();
                if fds.len() != regs.len() {
                    bad.extend(regs.iter().map(|r| (r.id, RejectReason::Malformed)));
                } else {
                    let mut marked: HashMap<[u8; 8], bool> = HashMap::new();
                    for (r, fd) in regs.into_iter().zip(&fds) {
                        match self.verify(fd.as_fd(), &r.handle, &mut marked) {
                            Ok(h) => match self.router.register(id, r.id, h) {
                                Ok(()) => ok.push(r.id),
                                Err(why) => bad.push((r.id, why)),
                            },
                            Err(why) => bad.push((r.id, why)),
                        }
                    }
                }
                drop(fds);
                let conn = self.conns.get_mut(&id).expect("caller checked");
                if !ok.is_empty() {
                    conn.out.push_back(Reply::Registered(ok).encode());
                }
                if !bad.is_empty() {
                    conn.out.push_back(Reply::Rejected(bad).encode());
                }
                Fate::Keep
            }
        }
    }

    /// Checks a registration against the descriptor that came with it and makes sure its
    /// file system is marked. Returns the handle the service computed itself.
    fn verify(
        &mut self,
        fd: BorrowedFd<'_>,
        claimed: &FileHandle,
        marked: &mut HashMap<[u8; 8], bool>,
    ) -> Result<FileHandle, RejectReason> {
        match handle::is_dir(fd) {
            Ok(true) => {}
            Ok(false) => return Err(RejectReason::NotDirectory),
            Err(_) => return Err(RejectReason::Malformed),
        }
        let h = handle::handle_of(fd).map_err(|_| RejectReason::Unsupported)?;
        if h != *claimed {
            return Err(RejectReason::BadHandle);
        }
        let ok = *marked
            .entry(h.fsid)
            .or_insert_with(|| self.source.watch(fd).is_ok());
        if !ok {
            return Err(RejectReason::Unsupported);
        }
        Ok(h)
    }

    /// Sends what is queued for a client without blocking. With `events`, also pulls its
    /// pending changes from the router.
    fn flush(&mut self, id: ClientId, events: bool) -> Fate {
        let Some(conn) = self.conns.get_mut(&id) else {
            return Fate::Drop("gone");
        };
        conn.blocked = false;
        loop {
            if conn.out.is_empty() {
                if !events {
                    break;
                }
                match self.router.next_output(id) {
                    Some(r) => conn.out.push_back(r.encode()),
                    None => break,
                }
            }
            let msg = conn.out.front().expect("not empty");
            match rustix::net::send(&conn.fd, msg, SendFlags::DONTWAIT | SendFlags::NOSIGNAL) {
                Ok(_) => {
                    conn.out.pop_front();
                }
                Err(rustix::io::Errno::AGAIN) => {
                    conn.blocked = true;
                    break;
                }
                Err(rustix::io::Errno::INTR) => {}
                Err(_) => return Fate::Drop("send failed"),
            }
        }
        if conn.close_when_flushed && conn.out.is_empty() {
            return Fate::Drop("protocol version mismatch");
        }
        Fate::Keep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(fsid: u8, bytes: &[u8]) -> FileHandle {
        FileHandle {
            fsid: [fsid; 8],
            handle_type: 1,
            bytes: bytes.into(),
        }
    }

    /// One fanotify event as the kernel lays it out, with the given info records.
    fn event(mask: u64, fd: i32, infos: &[Vec<u8>]) -> Vec<u8> {
        let body: usize = infos.iter().map(Vec::len).sum();
        let mut e = Vec::new();
        e.extend_from_slice(&((METADATA_LEN + body) as u32).to_ne_bytes());
        e.push(libc::FANOTIFY_METADATA_VERSION);
        e.push(0);
        e.extend_from_slice(&(METADATA_LEN as u16).to_ne_bytes());
        e.extend_from_slice(&mask.to_ne_bytes());
        e.extend_from_slice(&fd.to_ne_bytes());
        e.extend_from_slice(&1234i32.to_ne_bytes());
        for i in infos {
            e.extend_from_slice(i);
        }
        e
    }

    fn fid_info(info_type: u8, handle: &FileHandle, name: &[u8]) -> Vec<u8> {
        let mut r = vec![info_type, 0, 0, 0];
        r.extend_from_slice(&handle.fsid);
        r.extend_from_slice(&(handle.bytes.len() as u32).to_ne_bytes());
        r.extend_from_slice(&handle.handle_type.to_ne_bytes());
        r.extend_from_slice(&handle.bytes);
        r.extend_from_slice(name);
        if !name.is_empty() {
            r.push(0);
        }
        while r.len() % 4 != 0 {
            r.push(0);
        }
        let len = r.len() as u16;
        r[2..4].copy_from_slice(&len.to_ne_bytes());
        r
    }

    #[test]
    fn parses_directory_handles_and_overflow() {
        let a = h(1, b"handle-a");
        let b = h(2, b"bb");
        let mut buf = event(
            libc::FAN_CREATE,
            -1,
            &[fid_info(
                libc::FAN_EVENT_INFO_TYPE_DFID_NAME,
                &a,
                b"secret-name.txt",
            )],
        );
        buf.extend(event(
            libc::FAN_DELETE_SELF | libc::FAN_ONDIR,
            -1,
            &[fid_info(libc::FAN_EVENT_INFO_TYPE_DFID, &b, b"")],
        ));
        buf.extend(event(libc::FAN_Q_OVERFLOW, -1, &[]));
        // An unknown record type is skipped; a descriptor in an event is handed back.
        buf.extend(event(
            libc::FAN_ATTRIB,
            42,
            &[
                vec![99, 0, 8, 0, 1, 2, 3, 4],
                fid_info(libc::FAN_EVENT_INFO_TYPE_NEW_DFID_NAME, &a, b"x"),
            ],
        ));
        let (mut out, mut fds) = (Vec::new(), Vec::new());
        parse_events(&buf, &mut out, &mut fds);
        assert_eq!(
            out,
            vec![
                SourceEvent::Dir(a.clone()),
                SourceEvent::Dir(b),
                SourceEvent::Overflow,
                SourceEvent::Dir(a),
            ]
        );
        assert_eq!(fds, vec![42]);
    }

    #[test]
    fn malformed_records_stop_parsing_safely() {
        let a = h(1, b"abc");
        let good = event(
            libc::FAN_CREATE,
            -1,
            &[fid_info(libc::FAN_EVENT_INFO_TYPE_DFID_NAME, &a, b"n")],
        );
        // Every truncation of a valid buffer yields nothing or the whole event, never a panic.
        for len in 0..good.len() {
            let (mut out, mut fds) = (Vec::new(), Vec::new());
            parse_events(&good[..len], &mut out, &mut fds);
            assert!(out.is_empty(), "{len}");
        }
        // Lengths that lie.
        for (at, val) in [(0usize, 3u32), (0, 10_000), (6, 2), (6, 10_000)] {
            let mut bad = good.clone();
            if at == 0 {
                bad[0..4].copy_from_slice(&val.to_ne_bytes());
            } else {
                bad[6..8].copy_from_slice(&(val as u16).to_ne_bytes());
            }
            let (mut out, mut fds) = (Vec::new(), Vec::new());
            parse_events(&bad, &mut out, &mut fds);
            assert!(out.is_empty(), "{at} {val}");
        }
        // A handle longer than MAX_HANDLE or than its record is ignored.
        let mut rec = fid_info(libc::FAN_EVENT_INFO_TYPE_DFID_NAME, &a, b"");
        rec[12..16].copy_from_slice(&200u32.to_ne_bytes());
        let (mut out, mut fds) = (Vec::new(), Vec::new());
        parse_events(&event(libc::FAN_CREATE, -1, &[rec]), &mut out, &mut fds);
        assert!(out.is_empty());
        // Another metadata version is skipped whole.
        let mut v = good.clone();
        v[4] = 2;
        v.extend_from_slice(&good);
        let (mut out, mut fds) = (Vec::new(), Vec::new());
        parse_events(&v, &mut out, &mut fds);
        assert_eq!(out, vec![SourceEvent::Dir(a)]);
    }

    #[test]
    fn mount_points_by_device() {
        let info = "\
22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
30 22 259:2 /home/alice/sub /srv/bind rw - ext4 /dev/nvme0n1p2 rw
31 22 259:1 / /boot/efi rw - vfat /dev/nvme0n1p1 rw
32 22 0:50 / /media/my\\040disk rw - fuseblk /dev/sdb1 rw
33 22 bad line
";
        assert_eq!(
            mount_points_of((259, 2), info),
            vec![PathBuf::from("/"), PathBuf::from("/srv/bind")]
        );
        assert_eq!(
            mount_points_of((0, 50), info),
            vec![PathBuf::from("/media/my disk")]
        );
        assert!(mount_points_of((8, 1), info).is_empty());
        assert_eq!(unescape("a\\134b\\04"), b"a\\b\\04");
        assert_eq!(unescape("\\777"), b"\\777", "out of byte range stays as is");
    }

    #[test]
    fn the_real_mount_table_has_the_temp_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let fd = handle::open_dir(tmp.path()).unwrap();
        let dev = handle::dev_of(fd.as_fd()).unwrap();
        let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        let points = mount_points_of(dev, &info);
        assert!(!points.is_empty(), "{dev:?}");
        assert!(points.iter().any(|p| tmp.path().starts_with(p)));
    }

    /// The real kernel, as far as an unprivileged process can go: an inode mark (file system
    /// marks need CAP_SYS_ADMIN) on a directory, then a file created in it. The handle the
    /// kernel reports must equal the one `name_to_handle_at` gives, which routing relies on.
    #[test]
    fn kernel_reports_the_same_handle_as_name_to_handle_at() {
        let mut fan = match Fanotify::new() {
            Ok(f) => f,
            Err(e) => {
                eprintln!("skipped: unprivileged fanotify unavailable: {e}");
                return;
            }
        };
        let tmp = tempfile::tempdir().unwrap();
        let dir = handle::open_dir(tmp.path()).unwrap();
        // SAFETY: plain system call on descriptors we own.
        let rc = unsafe {
            libc::fanotify_mark(
                fan.fd.as_raw_fd(),
                libc::FAN_MARK_ADD,
                libc::FAN_CREATE | libc::FAN_DELETE | libc::FAN_ONDIR,
                dir.as_raw_fd(),
                std::ptr::null(),
            )
        };
        if rc != 0 {
            eprintln!(
                "skipped: inode mark refused: {}",
                io::Error::last_os_error()
            );
            return;
        }
        // A file system mark is refused without the capability (or works, as root).
        match fan.watch(dir.as_fd()) {
            Ok(()) => eprintln!("file system mark allowed: running privileged"),
            Err(e) => assert_eq!(e.raw_os_error(), Some(libc::EPERM), "{e}"),
        }
        std::fs::write(tmp.path().join("new-file"), b"x").unwrap();
        std::fs::create_dir(tmp.path().join("new-dir")).unwrap();
        let mut out = Vec::new();
        for _ in 0..50 {
            fan.read(&mut out).unwrap();
            if out.len() >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let want = SourceEvent::Dir(handle::handle_of(dir.as_fd()).unwrap());
        assert_eq!(out, vec![want.clone(), want]);
    }

    fn router() -> Router {
        Router::new(Limits {
            max_clients: 4,
            max_clients_per_uid: 2,
            max_registrations: 3,
            max_total_registrations: 5,
            max_queue: 2,
            coalesce: Duration::ZERO,
        })
    }

    fn drain(r: &mut Router, c: ClientId) -> Vec<Reply> {
        std::iter::from_fn(|| r.next_output(c)).collect()
    }

    /// TEST-11 with fake peers: a user only hears about what that user registered.
    #[test]
    fn events_reach_only_the_clients_that_registered_the_handle() {
        let mut r = router();
        let (alice, bob) = (1, 2);
        assert!(r.add_client(alice, 1000));
        assert!(r.add_client(bob, 1001));
        let private_a = h(1, b"alice-home");
        let private_b = h(1, b"bob-home");
        let shared = h(1, b"tmp");
        r.register(alice, 10, private_a.clone()).unwrap();
        r.register(alice, 11, shared.clone()).unwrap();
        r.register(bob, 10, private_b.clone()).unwrap();
        r.register(bob, 77, shared.clone()).unwrap();

        r.dispatch(&SourceEvent::Dir(private_a.clone()));
        assert_eq!(drain(&mut r, alice), vec![Reply::Changed(vec![10])]);
        assert!(
            drain(&mut r, bob).is_empty(),
            "bob never hears of alice's folder"
        );

        r.dispatch(&SourceEvent::Dir(private_b));
        assert!(drain(&mut r, alice).is_empty());
        assert_eq!(drain(&mut r, bob), vec![Reply::Changed(vec![10])]);

        // A folder both registered: each hears it under its own id only.
        r.dispatch(&SourceEvent::Dir(shared));
        assert_eq!(drain(&mut r, alice), vec![Reply::Changed(vec![11])]);
        assert_eq!(drain(&mut r, bob), vec![Reply::Changed(vec![77])]);

        // Same handle bytes on another file system, or with another type, is another folder.
        let mut other_fs = private_a.clone();
        other_fs.fsid = [9; 8];
        let mut other_type = private_a.clone();
        other_type.handle_type = 2;
        r.dispatch(&SourceEvent::Dir(other_fs));
        r.dispatch(&SourceEvent::Dir(other_type));
        r.dispatch(&SourceEvent::Dir(h(1, b"unregistered")));
        assert!(!r.has_output(alice) && !r.has_output(bob));

        // After unregistering or disconnecting, nothing more.
        r.unregister(alice, 10);
        r.dispatch(&SourceEvent::Dir(private_a.clone()));
        assert!(!r.has_output(alice));
        r.remove_client(bob);
        assert_eq!(r.total_registrations(), 1);
        r.dispatch(&SourceEvent::Dir(h(1, b"tmp")));
        assert_eq!(drain(&mut r, alice), vec![Reply::Changed(vec![11])]);
        assert!(drain(&mut r, bob).is_empty());
    }

    #[test]
    fn queues_are_bounded_and_overflow_becomes_lost() {
        let mut r = router();
        r.add_client(1, 1000);
        r.add_client(2, 1000);
        for (i, name) in [b"a", b"b", b"c"].iter().enumerate() {
            r.register(1, i as u32, h(1, *name)).unwrap();
        }
        r.register(2, 0, h(1, b"a")).unwrap();
        // Repeats coalesce.
        for _ in 0..5 {
            r.dispatch(&SourceEvent::Dir(h(1, b"a")));
        }
        r.dispatch(&SourceEvent::Dir(h(1, b"b")));
        assert_eq!(drain(&mut r, 1), vec![Reply::Changed(vec![0, 1])]);
        // A third distinct folder over a queue of two: lost, and the queue is cleared.
        for name in [b"a", b"b", b"c"] {
            r.dispatch(&SourceEvent::Dir(h(1, name)));
        }
        assert_eq!(drain(&mut r, 1), vec![Reply::Lost]);
        // Client 2 was not affected by client 1's overflow.
        assert_eq!(drain(&mut r, 2), vec![Reply::Changed(vec![0])]);
        // Events after "lost" are reported normally again.
        r.dispatch(&SourceEvent::Dir(h(1, b"c")));
        assert_eq!(drain(&mut r, 1), vec![Reply::Changed(vec![2])]);
        // A source overflow reaches everyone, once.
        r.dispatch(&SourceEvent::Dir(h(1, b"a")));
        r.dispatch(&SourceEvent::Overflow);
        r.dispatch(&SourceEvent::Overflow);
        assert_eq!(drain(&mut r, 1), vec![Reply::Lost]);
        assert_eq!(drain(&mut r, 2), vec![Reply::Lost]);
    }

    #[test]
    fn limits_on_clients_and_registrations() {
        let mut r = router();
        assert!(r.add_client(1, 1000));
        assert!(r.add_client(2, 1000));
        assert!(!r.add_client(3, 1000), "two clients per user");
        assert!(r.add_client(3, 1001));
        assert!(r.add_client(4, 1002));
        assert!(!r.add_client(5, 1003), "four clients in total");
        assert!(!r.add_client(4, 1004), "ids are unique");

        for i in 0..3 {
            r.register(1, i, h(1, &[i as u8])).unwrap();
        }
        assert_eq!(r.register(1, 9, h(1, b"x")), Err(RejectReason::Limit));
        assert_eq!(r.register(2, 0, h(1, b"y")), Ok(()));
        assert_eq!(r.register(2, 0, h(1, b"z")), Err(RejectReason::DuplicateId));
        r.register(2, 1, h(1, b"z")).unwrap();
        assert_eq!(
            r.register(3, 0, h(1, b"w")),
            Err(RejectReason::Limit),
            "five in total"
        );
        assert_eq!(r.register(99, 0, h(1, b"w")), Err(RejectReason::Malformed));

        r.remove_client(1);
        assert_eq!(r.total_registrations(), 2);
        assert!(r.add_client(5, 1000), "a slot for the user is free again");
        r.register(3, 0, h(1, b"w")).unwrap();
    }

    #[test]
    fn large_change_sets_are_split() {
        let mut r = Router::new(Limits {
            max_queue: 10_000,
            ..Limits::default()
        });
        r.add_client(1, 1000);
        for i in 0..2500u32 {
            let hd = h(1, &i.to_le_bytes());
            r.register(1, i, hd.clone()).unwrap();
            r.dispatch(&SourceEvent::Dir(hd));
        }
        let out = drain(&mut r, 1);
        let sizes: Vec<usize> = out
            .iter()
            .map(|m| match m {
                Reply::Changed(ids) => ids.len(),
                _ => 0,
            })
            .collect();
        assert_eq!(sizes, vec![MAX_IDS, MAX_IDS, 2500 - 2 * MAX_IDS]);
    }
}
