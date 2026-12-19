//! The wire protocol between the app and the watcher (TRD SEC-3, section 7.6).
//!
//! The socket is a Unix `SOCK_SEQPACKET` socket, so every message arrives whole and a
//! passed file descriptor belongs to exactly one message. Integers are little-endian.
//!
//! What crosses the socket, by design:
//! - client to service: registration ids chosen by the client, file handles (file system
//!   id, handle type and opaque handle bytes) and, with each registration, an open
//!   descriptor of the directory as proof that the client can reach it;
//! - service to client: registration ids, reject reasons, "lost" and its limits.
//!
//! Never any file name or path, in either direction.

use std::fmt;

/// Protocol version; a service answers [`Reply::Hello`] with its own and closes the
/// connection if the client's differs.
pub const VERSION: u16 = 1;

/// Where the service listens unless told otherwise (`RuntimeDirectory=everyfile-watchd`).
pub const DEFAULT_SOCKET: &str = "/run/everyfile-watchd/watchd.sock";

/// `MAX_HANDLE_SZ` of the kernel: the longest file handle.
pub const MAX_HANDLE: usize = 128;

/// Registrations per [`Request::Register`] message, so at most this many descriptors.
pub const MAX_BATCH: usize = 64;

/// Ids per [`Request::Unregister`], [`Reply::Registered`], [`Reply::Rejected`] or
/// [`Reply::Changed`] message.
pub const MAX_IDS: usize = 1024;

/// Upper bound on the size of any message.
pub const MAX_MESSAGE: usize = 3 + MAX_BATCH * (4 + 8 + 4 + 1 + MAX_HANDLE);

/// A directory's identity as the kernel reports it: the file system id (`f_fsid` of
/// `statfs`, the `fsid` of a fanotify record) and the handle from `name_to_handle_at`.
/// Two handles name the same directory when all three fields are equal.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct FileHandle {
    pub fsid: [u8; 8],
    pub handle_type: i32,
    pub bytes: Box<[u8]>,
}

impl fmt::Debug for FileHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FileHandle({:02x?}/{}/", self.fsid, self.handle_type)?;
        for b in self.bytes.iter() {
            write!(f, "{b:02x}")?;
        }
        write!(f, ")")
    }
}

/// One directory to watch. The message carrying it also carries, as `SCM_RIGHTS`, one
/// descriptor per registration in the same order: the directory opened by the client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registration {
    /// Chosen by the client; reported back in [`Reply::Changed`].
    pub id: u32,
    pub handle: FileHandle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Must be the first message.
    Hello { version: u16 },
    /// At most [`MAX_BATCH`] registrations, each with its descriptor.
    Register(Vec<Registration>),
    /// Stop watching these registrations.
    Unregister(Vec<u32>),
}

/// Why a registration was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum RejectReason {
    /// A limit of the service was reached (registrations per client or in total).
    Limit = 1,
    /// The handle does not match the descriptor sent with it.
    BadHandle = 2,
    /// The descriptor is not a directory.
    NotDirectory = 3,
    /// The directory's file system cannot be watched (no file handles, no fsid, or the
    /// kernel refused the mark, as on some network, FUSE or btrfs subvolume mounts).
    Unsupported = 4,
    /// The id is already registered on this connection.
    DuplicateId = 5,
    /// No descriptor came with the registration, or the message was inconsistent.
    Malformed = 6,
}

impl RejectReason {
    fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            1 => RejectReason::Limit,
            2 => RejectReason::BadHandle,
            3 => RejectReason::NotDirectory,
            4 => RejectReason::Unsupported,
            5 => RejectReason::DuplicateId,
            6 => RejectReason::Malformed,
            _ => return None,
        })
    }
}

impl fmt::Display for RejectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            RejectReason::Limit => "the watcher's registration limit was reached",
            RejectReason::BadHandle => "the file handle does not match the directory",
            RejectReason::NotDirectory => "not a directory",
            RejectReason::Unsupported => "this file system cannot be watched",
            RejectReason::DuplicateId => "duplicate registration id",
            RejectReason::Malformed => "malformed registration",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// The answer to [`Request::Hello`], with the limits that apply to this connection.
    Hello {
        version: u16,
        max_registrations: u32,
        max_queue: u32,
    },
    Registered(Vec<u32>),
    Rejected(Vec<(u32, RejectReason)>),
    /// These registered directories changed (an entry was created, deleted, moved, closed
    /// after writing or had its attributes changed, or the directory itself was deleted or
    /// moved). Re-read them.
    Changed(Vec<u32>),
    /// Events were lost (the kernel queue or this client's queue overflowed): treat every
    /// registered directory as changed.
    Lost,
}

const HELLO: u8 = 1;
const REGISTER: u8 = 2;
const UNREGISTER: u8 = 3;
const R_HELLO: u8 = 0x81;
const R_REGISTERED: u8 = 0x82;
const R_REJECTED: u8 = 0x83;
const R_CHANGED: u8 = 0x84;
const R_LOST: u8 = 0x85;

/// A message that does not decode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeError(pub &'static str);

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "malformed message: {}", self.0)
    }
}

impl std::error::Error for DecodeError {}

struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.buf.len() < n {
            return Err(DecodeError("truncated"));
        }
        let (a, b) = self.buf.split_at(n);
        self.buf = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn count(&mut self, max: usize) -> Result<usize, DecodeError> {
        let n = self.u16()? as usize;
        if n == 0 || n > max {
            return Err(DecodeError("bad count"));
        }
        Ok(n)
    }
    fn ids(&mut self) -> Result<Vec<u32>, DecodeError> {
        let n = self.count(MAX_IDS)?;
        (0..n).map(|_| self.u32()).collect()
    }
    fn end(self) -> Result<(), DecodeError> {
        if self.buf.is_empty() {
            Ok(())
        } else {
            Err(DecodeError("trailing bytes"))
        }
    }
}

fn put_ids(out: &mut Vec<u8>, ids: &[u32]) {
    out.extend_from_slice(&(ids.len() as u16).to_le_bytes());
    for id in ids {
        out.extend_from_slice(&id.to_le_bytes());
    }
}

impl Request {
    /// Encodes the message. Panics if a list is empty or longer than its limit, or a handle
    /// is longer than [`MAX_HANDLE`]: callers split their batches.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Request::Hello { version } => {
                out.push(HELLO);
                out.extend_from_slice(&version.to_le_bytes());
            }
            Request::Register(regs) => {
                assert!(!regs.is_empty() && regs.len() <= MAX_BATCH);
                out.push(REGISTER);
                out.extend_from_slice(&(regs.len() as u16).to_le_bytes());
                for r in regs {
                    assert!(r.handle.bytes.len() <= MAX_HANDLE);
                    out.extend_from_slice(&r.id.to_le_bytes());
                    out.extend_from_slice(&r.handle.fsid);
                    out.extend_from_slice(&r.handle.handle_type.to_le_bytes());
                    out.push(r.handle.bytes.len() as u8);
                    out.extend_from_slice(&r.handle.bytes);
                }
            }
            Request::Unregister(ids) => {
                assert!(!ids.is_empty() && ids.len() <= MAX_IDS);
                out.push(UNREGISTER);
                put_ids(&mut out, ids);
            }
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Request, DecodeError> {
        if buf.len() > MAX_MESSAGE {
            return Err(DecodeError("too long"));
        }
        let mut r = Reader { buf };
        let msg = match r.u8()? {
            HELLO => Request::Hello { version: r.u16()? },
            REGISTER => {
                let n = r.count(MAX_BATCH)?;
                let mut regs = Vec::with_capacity(n);
                for _ in 0..n {
                    let id = r.u32()?;
                    let fsid: [u8; 8] = r.take(8)?.try_into().unwrap();
                    let handle_type = r.u32()? as i32;
                    let len = r.u8()? as usize;
                    if len == 0 || len > MAX_HANDLE {
                        return Err(DecodeError("bad handle length"));
                    }
                    let bytes = r.take(len)?.into();
                    regs.push(Registration {
                        id,
                        handle: FileHandle {
                            fsid,
                            handle_type,
                            bytes,
                        },
                    });
                }
                Request::Register(regs)
            }
            UNREGISTER => Request::Unregister(r.ids()?),
            _ => return Err(DecodeError("unknown request")),
        };
        r.end()?;
        Ok(msg)
    }
}

impl Reply {
    /// Encodes the message. Panics if a list is empty or longer than [`MAX_IDS`].
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Reply::Hello {
                version,
                max_registrations,
                max_queue,
            } => {
                out.push(R_HELLO);
                out.extend_from_slice(&version.to_le_bytes());
                out.extend_from_slice(&max_registrations.to_le_bytes());
                out.extend_from_slice(&max_queue.to_le_bytes());
            }
            Reply::Registered(ids) => {
                assert!(!ids.is_empty() && ids.len() <= MAX_IDS);
                out.push(R_REGISTERED);
                put_ids(&mut out, ids);
            }
            Reply::Rejected(items) => {
                assert!(!items.is_empty() && items.len() <= MAX_IDS);
                out.push(R_REJECTED);
                out.extend_from_slice(&(items.len() as u16).to_le_bytes());
                for (id, why) in items {
                    out.extend_from_slice(&id.to_le_bytes());
                    out.push(*why as u8);
                }
            }
            Reply::Changed(ids) => {
                assert!(!ids.is_empty() && ids.len() <= MAX_IDS);
                out.push(R_CHANGED);
                put_ids(&mut out, ids);
            }
            Reply::Lost => out.push(R_LOST),
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Reply, DecodeError> {
        if buf.len() > MAX_MESSAGE {
            return Err(DecodeError("too long"));
        }
        let mut r = Reader { buf };
        let msg = match r.u8()? {
            R_HELLO => Reply::Hello {
                version: r.u16()?,
                max_registrations: r.u32()?,
                max_queue: r.u32()?,
            },
            R_REGISTERED => Reply::Registered(r.ids()?),
            R_REJECTED => {
                let n = r.count(MAX_IDS)?;
                let mut items = Vec::with_capacity(n);
                for _ in 0..n {
                    let id = r.u32()?;
                    let why =
                        RejectReason::from_u8(r.u8()?).ok_or(DecodeError("unknown reason"))?;
                    items.push((id, why));
                }
                Reply::Rejected(items)
            }
            R_CHANGED => Reply::Changed(r.ids()?),
            R_LOST => Reply::Lost,
            _ => return Err(DecodeError("unknown reply")),
        };
        r.end()?;
        Ok(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handle(b: &[u8]) -> FileHandle {
        FileHandle {
            fsid: [1, 2, 3, 4, 5, 6, 7, 8],
            handle_type: 0x81,
            bytes: b.into(),
        }
    }

    #[test]
    fn requests_round_trip() {
        let regs: Vec<Registration> = (0..MAX_BATCH as u32)
            .map(|id| Registration {
                id,
                handle: handle(&[id as u8; MAX_HANDLE][..1 + id as usize % MAX_HANDLE]),
            })
            .collect();
        for m in [
            Request::Hello { version: VERSION },
            Request::Register(regs),
            Request::Unregister(vec![1, u32::MAX]),
            Request::Unregister((0..MAX_IDS as u32).collect()),
        ] {
            let bytes = m.encode();
            assert!(bytes.len() <= MAX_MESSAGE);
            assert_eq!(Request::decode(&bytes), Ok(m));
        }
    }

    #[test]
    fn replies_round_trip() {
        for m in [
            Reply::Hello {
                version: 1,
                max_registrations: 10,
                max_queue: 20,
            },
            Reply::Registered(vec![7]),
            Reply::Rejected(vec![(1, RejectReason::Limit), (2, RejectReason::Malformed)]),
            Reply::Changed((0..MAX_IDS as u32).collect()),
            Reply::Lost,
        ] {
            assert_eq!(Reply::decode(&m.encode()), Ok(m));
        }
    }

    #[test]
    fn malformed_messages_are_rejected() {
        let good = Request::Register(vec![Registration {
            id: 1,
            handle: handle(b"abcd"),
        }])
        .encode();
        // Every truncation fails, and so do trailing bytes.
        for len in 0..good.len() {
            assert!(Request::decode(&good[..len]).is_err(), "{len}");
        }
        let mut long = good.clone();
        long.push(0);
        assert!(Request::decode(&long).is_err());
        // Zero-length and oversized handles.
        let mut zero = good.clone();
        zero[3 + 4 + 8 + 4] = 0;
        assert!(Request::decode(&zero).is_err());
        let mut big = vec![REGISTER, 1, 0, 0, 0, 0, 0];
        big.extend_from_slice(&[0; 12]);
        big.push(MAX_HANDLE as u8 + 1);
        big.extend_from_slice(&[0; MAX_HANDLE + 1]);
        assert_eq!(Request::decode(&big), Err(DecodeError("bad handle length")));
        // Counts of zero or above the limit.
        assert!(Request::decode(&[UNREGISTER, 0, 0]).is_err());
        let too_many = (MAX_BATCH as u16 + 1).to_le_bytes();
        assert!(Request::decode(&[REGISTER, too_many[0], too_many[1]]).is_err());
        assert!(Request::decode(&[0x7f]).is_err());
        assert!(Request::decode(&vec![HELLO; MAX_MESSAGE + 1]).is_err());
        assert!(Reply::decode(&[R_REJECTED, 1, 0, 1, 0, 0, 0, 99]).is_err());
        assert!(Reply::decode(&[R_LOST, 0]).is_err());
        assert!(Reply::decode(&[]).is_err());
    }

    #[test]
    fn handle_debug_shows_no_more_than_bytes() {
        let s = format!("{:?}", handle(b"\x01\xff"));
        assert!(s.contains("01ff"), "{s}");
    }
}
