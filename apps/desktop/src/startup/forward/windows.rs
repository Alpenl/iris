//! Local-only Windows open requests. The selected parent directory and
//! portable bit identify a profile location. Only its live writer may
//! register the first pipe instance. No protocol accepts player commands.
mod disk;
mod identity;
#[cfg(test)]
mod tests;

pub(super) use disk::{local, writable};
use identity::{Identity, alive};
use iris_base::rt::CancelToken;
use std::{
    fs::{File, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{
            ERROR_NO_DATA, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, INVALID_HANDLE_VALUE,
        },
        Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, SECURITY_ANONYMOUS,
        },
        System::{
            Com::CoCreateGuid,
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_NOWAIT,
                PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PeekNamedPipe, SetNamedPipeHandleState,
            },
        },
    },
    core::GUID,
};

pub(super) const MAX_PAYLOAD: usize = 64 * 1024;
const HANDSHAKE: Duration = Duration::from_millis(800);
const ROUTE: Duration = Duration::from_secs(2);
type Ticket = [u8; 16];

fn require(ok: bool) -> io::Result<()> {
    ok.then_some(()).ok_or(ErrorKind::PermissionDenied.into())
}

fn ticket() -> io::Result<Ticket> {
    let mut id = GUID::default();
    // SAFETY: a writable GUID of the required size. Uniqueness only;
    // authentication is established independently using process tokens.
    require(unsafe { CoCreateGuid(&mut id) } == 0)?;
    let mut bytes = [0; 16];
    bytes[..4].copy_from_slice(&id.data1.to_le_bytes());
    bytes[4..6].copy_from_slice(&id.data2.to_le_bytes());
    bytes[6..8].copy_from_slice(&id.data3.to_le_bytes());
    bytes[8..].copy_from_slice(&id.data4);
    Ok(bytes)
}

pub(super) struct Endpoint {
    name: String,
    scope: [u8; 33],
    owner: Identity,
}

impl Endpoint {
    pub(super) fn new(parent: &Path, portable: bool) -> io::Result<Self> {
        let owner = Identity::current()?;
        require(owner.session != 0)?;
        let (volume, index) = disk::object(parent, true)?;
        let role = u8::from(portable);
        let name = format!(
            r"\\.\pipe\Iris.Next.Open.0.{}.{:x}.{volume:x}.{index:x}.{role}",
            owner.session, owner.logon,
        );
        let mut scope = [0; 33];
        scope[..8].copy_from_slice(b"IRISWIN0");
        scope[8..16].copy_from_slice(&volume.to_le_bytes());
        scope[16..32].copy_from_slice(&index.to_le_bytes());
        scope[32] = role;
        Ok(Self { name, scope, owner })
    }

    pub(super) fn listen(self) -> io::Result<Listener> {
        let name: Vec<_> = self.name.encode_utf16().chain([0]).collect();
        let file = self.owner.with_acl(|security| {
            // SAFETY: the local name is NUL terminated. The ACL lives
            // through creation; no handle is shared with child processes.
            let raw = unsafe {
                CreateNamedPipeW(
                    name.as_ptr(),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                    PIPE_TYPE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    1,
                    128,
                    (MAX_PAYLOAD + 32) as u32,
                    0,
                    security,
                )
            };
            if raw == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: sole ownership of the newly created server handle.
            Ok(unsafe { File::from_raw_handle(raw) })
        })?;
        Ok(Listener {
            endpoint: self,
            file,
        })
    }

    fn connect(&self) -> io::Result<File> {
        let file = OpenOptions::new()
            .access_mode(identity::ACCESS)
            .security_qos_flags(SECURITY_ANONYMOUS)
            .open(&self.name)?;
        // SAFETY: the connected client handle and mode are live. No remote
        // collection settings are requested. Never wait for a busy pipe.
        require(
            unsafe { SetNamedPipeHandleState(file.as_raw_handle(), &PIPE_NOWAIT, null(), null()) }
                != 0,
        )?;
        Ok(file)
    }

    fn begin<'a>(&self, file: &'a File) -> io::Result<(Link<'a>, Ticket)> {
        let mut link = Link {
            file,
            peer: self.owner.peer(file, false)?,
            // The synchronous secondary has no listener service. Retain one
            // token and a single absolute deadline across the whole request.
            stop: CancelToken::new(),
            until: Instant::now() + HANDSHAKE + ROUTE + Duration::from_millis(200),
        };
        let mut scope = [0; 33];
        link.read(&mut scope)?;
        require(scope == self.scope)?;
        let mut ticket = Ticket::default();
        link.read(&mut ticket)?;
        Ok((link, ticket))
    }

    pub(super) fn send(&self, payload: &[u8]) -> io::Result<()> {
        require((1..=MAX_PAYLOAD).contains(&payload.len()))?;
        let file = self.connect()?;
        let (mut link, ticket) = self.begin(&file)?;
        link.write(&ticket)?;
        link.write(&(payload.len() as u32).to_le_bytes())?;
        link.write(payload)?;
        let mut ack = Ticket::default();
        link.read(&mut ack)?;
        require(ack == ticket)?;
        // Tell the server that DisconnectNamedPipe can no longer discard
        // our confirmation. The open has already been acknowledged.
        let _ = link.write(&[1]);
        Ok(())
    }
}

pub(super) struct Listener {
    endpoint: Endpoint,
    file: File,
}

struct Connected<'a>(&'a File);

impl Drop for Connected<'_> {
    fn drop(&mut self) {
        // SAFETY: the server remains owned by the listener. Disconnecting
        // drops this one client. Rearm the same nonblocking instance before
        // a subsequent process tries to open it. No operation stays pending.
        unsafe {
            if DisconnectNamedPipe(self.0.as_raw_handle()) != 0 {
                ConnectNamedPipe(self.0.as_raw_handle(), null_mut());
            }
        }
    }
}

impl Listener {
    pub(super) fn receive(&self, stop: &CancelToken) -> io::Result<(Vec<u8>, Reply<'_>)> {
        if stop.is_cancelled() {
            return Err(ErrorKind::Interrupted.into());
        }
        // SAFETY: a non-overlapped PIPE_NOWAIT handle never queues an I/O
        // operation that could outlive the listener or a stack buffer.
        // With PIPE_NOWAIT a successful first call starts listening after
        // a disconnect. Only ERROR_PIPE_CONNECTED proves a real client.
        if unsafe { ConnectNamedPipe(self.file.as_raw_handle(), null_mut()) } != 0 {
            return Err(ErrorKind::WouldBlock.into());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_PIPE_LISTENING as i32) {
            return Err(ErrorKind::WouldBlock.into());
        }
        if error.raw_os_error() == Some(ERROR_NO_DATA as i32) {
            drop(Connected(&self.file));
        }
        if error.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) {
            return Err(error);
        }
        let connection = Connected(&self.file);
        let mut link = Link {
            file: &self.file,
            peer: self.endpoint.owner.peer(&self.file, true)?,
            stop: stop.clone(),
            until: Instant::now() + HANDSHAKE,
        };
        let ticket = ticket()?;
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
        link.until = Instant::now() + ROUTE;
        let mut reply = Reply {
            link,
            ticket,
            _connection: connection,
        };
        require(reply.live())?;
        Ok((payload, reply))
    }
}

pub(super) struct Reply<'a> {
    link: Link<'a>,
    ticket: Ticket,
    _connection: Connected<'a>,
}

impl Reply<'_> {
    pub(super) fn expires(&self) -> Instant {
        self.link.until
    }

    pub(super) fn live(&mut self) -> bool {
        self.link.active() && matches!(self.link.available(), Ok(0))
    }

    pub(super) fn acknowledge(mut self) -> io::Result<()> {
        require(self.live())?;
        self.link.write(&self.ticket)?;
        // FlushFileBuffers can wait forever on an unresponsive peer.
        // Retain this instance until consumption, disconnect or deadline.
        let mut consumed = [0];
        self.link.read(&mut consumed)?;
        require(consumed == [1])
    }
}

struct Link<'a> {
    file: &'a File,
    peer: OwnedHandle,
    stop: CancelToken,
    until: Instant,
}

impl Link<'_> {
    fn active(&self) -> bool {
        !self.stop.is_cancelled() && Instant::now() < self.until && alive(&self.peer)
    }

    fn available(&self) -> io::Result<u32> {
        let mut available = 0;
        // SAFETY: no output buffer is supplied, only a valid byte counter.
        let ok = unsafe {
            PeekNamedPipe(
                self.file.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        };
        require(ok != 0)?;
        Ok(available)
    }

    fn read(&mut self, mut data: &mut [u8]) -> io::Result<()> {
        while !data.is_empty() {
            require(self.active())?;
            if self.available()? == 0 {
                super::wait_for_io(&self.stop, self.until)?;
                continue;
            }
            let read = self.file.read(data)?;
            require(read > 0)?;
            data = &mut data[read..];
        }
        Ok(())
    }

    fn write(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            require(self.active())?;
            let written = self.file.write(data)?;
            if written == 0 {
                super::wait_for_io(&self.stop, self.until)?;
            }
            data = &data[written..];
        }
        Ok(())
    }
}
