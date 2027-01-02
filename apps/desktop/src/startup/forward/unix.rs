//! A single, authenticated local connection carries a single open gesture.
//! The receiver issues a fresh ticket before any paths cross the socket.
//! An unacknowledged gesture is never retried against another owner.
use super::peer;
use iris_base::rt::CancelToken;
use std::{
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const VERSION: &[u8; 8] = b"IRISOPN0";
pub(super) const MAX_PAYLOAD: usize = 64 * 1024;
const HANDSHAKE: Duration = Duration::from_millis(800);
const ROUTE: Duration = Duration::from_secs(2);
type Ticket = [u8; 16];

fn require(ok: bool) -> io::Result<()> {
    ok.then_some(()).ok_or(ErrorKind::InvalidData.into())
}

fn socket_id(path: &Path) -> io::Result<(u64, u64)> {
    let meta = path.symlink_metadata()?;
    require(meta.file_type().is_socket() && meta.nlink() == 1 && meta.uid() == peer::user())?;
    Ok((meta.dev(), meta.ino()))
}

#[derive(PartialEq, Eq)]
pub(super) struct Endpoint {
    name: PathBuf,
    // An identity alone can be copied. A pathname alone can be replaced.
    scope: [u8; 32],
}

impl Endpoint {
    pub(super) fn new(root: &Path, profile: u64) -> io::Result<Self> {
        let meta = root.symlink_metadata()?;
        require(
            profile != 0
                && meta.is_dir()
                && meta.uid() == peer::user()
                && meta.mode() & 0o777 == 0o700
                && root.canonicalize()? == root,
        )?;
        let mut scope = [0; 32];
        scope[..8].copy_from_slice(VERSION);
        scope[8..16].copy_from_slice(&profile.to_le_bytes());
        scope[16..24].copy_from_slice(&meta.dev().to_le_bytes());
        scope[24..].copy_from_slice(&meta.ino().to_le_bytes());
        Ok(Self {
            name: root.join(".open-v0"),
            scope,
        })
    }

    /// Called only by the existing profile writer's owner. Never unlink a
    /// non-socket, a live service or a replaced socket at this pathname.
    pub(super) fn listen(self) -> io::Result<Listener> {
        match socket_id(&self.name) {
            Ok(old) => {
                if !matches!(peer::dial(&self.name), Err(e) if e.kind() == ErrorKind::ConnectionRefused)
                    || socket_id(&self.name)? != old
                {
                    return Err(ErrorKind::AddrInUse.into());
                }
                fs::remove_file(&self.name)?;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let socket = UnixListener::bind(&self.name)?;
        let stamp = socket_id(&self.name)?;
        let listener = Listener {
            endpoint: self,
            socket,
            stamp,
        };
        listener.socket.set_nonblocking(true)?;
        Ok(listener)
    }

    fn connect(&self) -> io::Result<(Link, Ticket)> {
        let stamp = socket_id(&self.name)?;
        let mut link = Link::new(
            peer::dial(&self.name)?,
            HANDSHAKE + ROUTE,
            CancelToken::new(),
        )?;
        let mut scope = [0; 32];
        link.read(&mut scope)?;
        require(scope == self.scope && stamp == socket_id(&self.name)?)?;
        let mut ticket = Ticket::default();
        link.read(&mut ticket)?;
        peer::verify(&link.stream)?;
        Ok((link, ticket))
    }

    pub(super) fn send(&self, payload: &[u8]) -> io::Result<()> {
        require((1..=MAX_PAYLOAD).contains(&payload.len()))?;
        let (mut link, ticket) = self.connect()?;
        link.write(&ticket)?;
        link.write(&(payload.len() as u32).to_le_bytes())?;
        link.write(payload)?;
        let mut ack = Ticket::default();
        link.read(&mut ack)?;
        require(ack == ticket)
    }
}

pub(super) struct Listener {
    endpoint: Endpoint,
    socket: UnixListener,
    stamp: (u64, u64),
}

impl Drop for Listener {
    fn drop(&mut self) {
        let path = &self.endpoint.name;
        if socket_id(path).is_ok_and(|now| now == self.stamp) {
            let _ = fs::remove_file(path);
        }
    }
}

impl Listener {
    pub(super) fn receive(&self, stop: &CancelToken) -> io::Result<(Vec<u8>, Reply)> {
        if stop.is_cancelled() {
            return Err(ErrorKind::Interrupted.into());
        }
        let (stream, _) = self.socket.accept()?;
        require(socket_id(&self.endpoint.name)? == self.stamp)?;
        let mut link = Link::new(stream, HANDSHAKE, stop.clone())?;
        let mut ticket = Ticket::default();
        File::open("/dev/urandom")?.read_exact(&mut ticket)?;
        link.write(&self.endpoint.scope)?;
        link.write(&ticket)?;
        let mut echo = Ticket::default();
        link.read(&mut echo)?;
        require(echo == ticket)?;
        let mut size = [0; 4];
        link.read(&mut size)?;
        let size = u32::from_le_bytes(size) as usize;
        require((1..=MAX_PAYLOAD).contains(&size))?;
        let mut payload = vec![0; size];
        link.read(&mut payload)?;
        peer::verify(&link.stream)?;
        link.until = Instant::now() + ROUTE;
        let mut reply = Reply { link, ticket };
        require(reply.live())?;
        Ok((payload, reply))
    }
}

pub(super) struct Reply {
    link: Link,
    ticket: Ticket,
}

impl Reply {
    pub(super) fn expires(&self) -> Instant {
        self.link.until
    }

    /// EOF revokes a waiting handoff. A second frame on a connection is
    /// invalid, including a duplicate of the first request.
    pub(super) fn live(&mut self) -> bool {
        !self.link.stop.is_cancelled()
            && Instant::now() < self.expires()
            && matches!(self.link.stream.read(&mut [0]), Err(e) if e.kind() == ErrorKind::WouldBlock)
    }

    pub(super) fn acknowledge(mut self) -> io::Result<()> {
        require(self.live())?;
        self.link.write(&self.ticket)
    }
}

struct Link {
    stream: UnixStream,
    stop: CancelToken,
    until: Instant,
}

impl Link {
    fn new(stream: UnixStream, timeout: Duration, stop: CancelToken) -> io::Result<Self> {
        peer::verify(&stream)?;
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            stop,
            until: Instant::now() + timeout,
        })
    }

    fn read(&mut self, data: &mut [u8]) -> io::Result<()> {
        self.transfer(data.len(), |io, at| io.read(&mut data[at..]))
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.transfer(data.len(), |io, at| io.write(&data[at..]))
    }

    fn transfer(
        &mut self,
        len: usize,
        mut operation: impl FnMut(&mut UnixStream, usize) -> io::Result<usize>,
    ) -> io::Result<()> {
        let mut at = 0;
        while at < len {
            if self.stop.is_cancelled() {
                return Err(ErrorKind::Interrupted.into());
            }
            if Instant::now() >= self.until {
                return Err(ErrorKind::TimedOut.into());
            }
            match operation(&mut self.stream, at) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(count) => at += count,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    super::wait_for_io(&self.stop, self.until)?;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
