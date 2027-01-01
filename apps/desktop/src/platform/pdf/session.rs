//! One process per page. The managed caller drives bounded I/O and reaps
//! the process on every return path, including cancellation or bad output.
use super::{
    ApprovedPdfHost,
    channel::{StdoutPoll, WorkerChannel},
    process::WorkerProcess,
    record::{self, MAX_CHUNK, MAX_EDGE, MAX_PAGES, READY},
};
use iris_app::document::{DocumentError as Error, PageRequest, PageText, RenderedPage};
use iris_base::rt::Deadline;
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(12);
const POLL: Duration = Duration::from_millis(15);
pub(super) const MEMORY: u64 = 384 << 20;
const _: () = {
    assert!(MAX_EDGE == iris_app::document::MAX_PAGE_EDGE);
    assert!(MAX_PAGES == iris_app::document::MAX_PAGES);
    assert!(MAX_CHUNK <= iris_app::resources::MAX_READ_BYTES);
};

pub(super) struct Backend {
    host: Arc<dyn ApprovedPdfHost>,
    in_use: AtomicU8,
}

struct Slot<'a>(&'a AtomicU8);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Backend {
    pub(super) fn new(host: Arc<dyn ApprovedPdfHost>) -> Self {
        Self {
            host,
            in_use: AtomicU8::new(0),
        }
    }

    pub(super) fn active(&self) -> bool {
        !self.host.revocation().is_cancelled()
    }

    pub(super) fn window_token(&self) -> Option<iris_base::rt::CancelToken> {
        self.host.revocation().child().ok()
    }

    fn reserve(&self) -> Result<Slot<'_>, Error> {
        self.in_use
            .try_update(Ordering::AcqRel, Ordering::Acquire, |busy| {
                (busy < 2).then_some(busy + 1)
            })
            .map_err(|_| Error::Render)?;
        Ok(Slot(&self.in_use))
    }

    pub(super) fn render(&self, request: &PageRequest) -> Result<RenderedPage, Error> {
        let _slot = self.reserve()?;
        if !self.active() {
            return Err(Error::Render);
        }
        let deadline = Deadline::after(TIMEOUT);
        let (stream, channel) = WorkerChannel::pair(POLL).map_err(|_| Error::Render)?;
        let child = self
            .host
            .launch(channel, deadline)
            .map_err(|_| Error::Render)?;
        let mut job = Job {
            child,
            request,
            backend: self,
            deadline,
            stream,
        };
        job.transfer()
    }
}

struct Job<'a> {
    child: WorkerProcess,
    request: &'a PageRequest,
    backend: &'a Backend,
    deadline: Deadline,
    stream: WorkerChannel,
}

impl Drop for Job<'_> {
    fn drop(&mut self) {
        self.stream.shutdown_both();
        // WorkerProcess::drop guarantees kill + reap on every exit path.
    }
}

impl Job<'_> {
    fn check(&mut self) -> Result<bool, Error> {
        self.request.check()?;
        if !self.backend.active() || self.deadline.is_expired() {
            return Err(Error::Render);
        }
        let code = match self.child.try_wait().map_err(|_| Error::Render)? {
            Some(code) => code,
            None => match self.child.memory_bytes() {
                Ok(bytes) if bytes <= MEMORY => return Ok(false),
                Ok(_) => return Err(Error::Size),
                // Exit can race the resource query. Only accept a confirmed exit.
                Err(_) => self
                    .child
                    .try_wait()
                    .map_err(|_| Error::Render)?
                    .ok_or(Error::Render)?,
            },
        };
        match code {
            0 => Ok(true),
            c if c == i32::from(record::PASSWORD) => Err(Error::Password),
            c if c == i32::from(record::PAGE_NUMBER) => Err(Error::PageNumber),
            c if c == i32::from(record::SIZE) => Err(Error::Size),
            _ => Err(Error::Render),
        }
    }

    fn wait(&mut self) -> Result<(), Error> {
        while !self.check()? {
            self.backend
                .host
                .revocation()
                .sleep_until(self.deadline.min_duration(POLL))
                .map_err(|_| Error::Render)?;
        }
        Ok(())
    }

    fn io(
        &mut self,
        mut operation: impl FnMut(&mut WorkerChannel) -> io::Result<usize>,
    ) -> Result<usize, Error> {
        loop {
            self.check()?;
            match operation(&mut self.stream) {
                Ok(n) => return Ok(n),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::Interrupted
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::WouldBlock
                    ) =>
                {
                    continue;
                }
                Err(_) => return Err(Error::Render),
            }
        }
    }

    fn finish_early_close(&mut self) -> Result<usize, Error> {
        let _ = self.stream.shutdown_write();
        self.wait()?;
        Err(Error::InvalidResult)
    }

    fn send(&mut self, mut data: &[u8]) -> Result<(), Error> {
        while !data.is_empty() {
            self.check()?;
            match self.stream.write(data) {
                Ok(0) => {
                    self.finish_early_close()?;
                }
                Ok(n) => data = &data[n..],
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::Interrupted
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::WouldBlock
                    ) =>
                {
                    match self.stream.poll_stdout() {
                        Ok(StdoutPoll::Empty) => continue,
                        // Rogue output before request completion would deadlock both pipes.
                        Ok(StdoutPoll::ReadyByte) => return Err(Error::InvalidResult),
                        Ok(StdoutPoll::Eof) | Err(_) => {
                            self.finish_early_close()?;
                        }
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
                    ) || matches!(error.raw_os_error(), Some(109 | 232 | 233)) =>
                {
                    self.finish_early_close()?;
                }
                Err(_) => return Err(Error::Render),
            }
        }
        Ok(())
    }

    fn receive(&mut self, buffer: &mut [u8]) -> Result<(), Error> {
        for mut part in buffer.chunks_mut(MAX_CHUNK) {
            while !part.is_empty() {
                let count = self.io(|stream| stream.read(part))?;
                if count == 0 {
                    self.wait()?;
                    return Err(Error::InvalidResult);
                }
                part = &mut part[count..];
            }
        }
        Ok(())
    }

    fn transfer(&mut self) -> Result<RenderedPage, Error> {
        let mut ready = [0; READY.len()];
        self.receive(&mut ready)?;
        if ready != READY {
            return Err(Error::InvalidResult);
        }
        let size = self.request.size();
        let page = self.request.page();
        self.send(record::encode([size as u32, page]).as_flattened())?;
        let mut offset = 0;
        while offset < size {
            self.check()?;
            let len = (size - offset).min(MAX_CHUNK as u64) as usize;
            let bytes = self.request.read_at(offset, len)?;
            if bytes.len() != len {
                return Err(Error::Source);
            }
            self.send(&bytes)?;
            offset += len as u64;
        }
        self.stream.shutdown_write().map_err(|_| Error::Render)?;
        let mut words = [[0; 4]; 5];
        self.receive(words.as_flattened_mut())?;
        let [number, count, width, height, len] = record::decode(words);
        let pixels = validate(page, number, count, width, height, len)?;
        let mut bgra = vec![0; pixels];
        let mut text = vec![0; len as usize];
        self.receive(&mut bgra)?;
        self.receive(&mut text)?;
        if self.io(|stream| stream.read(&mut [0]))? != 0 {
            return Err(Error::InvalidResult);
        }
        self.wait()?;
        let text = if text.is_empty() {
            PageText::Unavailable
        } else {
            PageText::Extracted(String::from_utf8(text).map_err(|_| Error::InvalidResult)?)
        };
        Ok(RenderedPage {
            page,
            count,
            width,
            height,
            bgra,
            text,
        })
    }
}

fn validate(
    expected: u32,
    page: u32,
    count: u32,
    width: u32,
    height: u32,
    len: u32,
) -> Result<usize, Error> {
    if page != expected
        || !(1..=MAX_PAGES).contains(&count)
        || !(1..=count).contains(&page)
        || !(1..=MAX_EDGE).contains(&width)
        || !(1..=MAX_EDGE).contains(&height)
        || len as usize > MAX_CHUNK
    {
        return Err(Error::InvalidResult);
    }
    Ok(width as usize * height as usize * 4)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::pdf::channel::WorkerEndpoint;
    use iris_base::rt::CancelToken;

    #[test]
    fn a_backend_allows_only_two_active_jobs_and_honors_revocation() {
        struct Deny(CancelToken);
        impl ApprovedPdfHost for Deny {
            fn revocation(&self) -> &CancelToken {
                &self.0
            }
            fn launch(&self, _: WorkerEndpoint, _: Deadline) -> io::Result<WorkerProcess> {
                panic!("reservation must not start a process");
            }
        }
        let backend = Backend::new(Arc::new(Deny(CancelToken::new())));
        let first = backend.reserve().unwrap();
        let _second = backend.reserve().unwrap();
        assert_eq!(backend.reserve().err(), Some(Error::Render));
        drop(first);
        assert!(backend.reserve().is_ok());
        assert!(backend.active());
        backend.host.revocation().cancel();
        assert!(!backend.active());
    }

    #[test]
    fn untrusted_sizes_and_page_numbers_are_checked_before_allocation() {
        assert_eq!(validate(3, 3, 80, 2048, 1024, 9), Ok(8 << 20));
        for [number, count, w, h, len] in [
            [1, 80, 1, 1, 0],
            [3, 1, 1, 1, 0],
            [3, 10001, 1, 1, 0],
            [3, 80, u32::MAX, u32::MAX, 0],
            [3, 80, 0, 1, 0],
            [3, 80, 1, 2049, 0],
            [3, 80, 1, 1, u32::MAX],
        ] {
            assert_eq!(
                validate(3, number, count, w, h, len),
                Err(Error::InvalidResult)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn fault_handshake_partial_extra_password_and_stall_cancel_reap_child() {
        use iris_app::{
            document::{DocumentView, PageTarget},
            resources::{ReadError, ReadPurpose, ReadSource, ResourceId},
        };
        use std::{
            process::{Command, Stdio},
            sync::atomic::AtomicU32,
            time::Instant,
        };

        struct ShellFault {
            script: &'static str,
            revoke: CancelToken,
            child_pid: AtomicU32,
        }

        impl ApprovedPdfHost for ShellFault {
            fn revocation(&self) -> &CancelToken {
                &self.revoke
            }
            fn launch(
                &self,
                channel: WorkerEndpoint,
                deadline: Deadline,
            ) -> io::Result<WorkerProcess> {
                if self.revoke.is_cancelled() || deadline.is_expired() {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                let (stdin, stdout) = channel.into_stdio()?;
                let child = Command::new("/bin/sh")
                    .arg("-c")
                    .arg(self.script)
                    .stdin(stdin)
                    .stdout(stdout)
                    .stderr(Stdio::null())
                    .spawn()?;
                self.child_pid.store(child.id(), Ordering::Release);
                Ok(WorkerProcess::from_child(child))
            }
        }

        fn assert_reaped(pid: u32) {
            unsafe extern "C" {
                fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
            }
            assert_ne!(pid, 0);
            let mut st = 0;
            // WNOHANG = 1 -> already reaped -> -1 with ECHILD.
            assert_eq!(unsafe { waitpid(pid as i32, &mut st, 1) }, -1);
        }

        let make_source = |profile: u64, bytes: Vec<u8>| {
            let size = bytes.len() as u64;
            let id = ResourceId {
                profile,
                account: 0,
                source: 1,
                object: 1,
                revision: 1,
                representation: 0,
            };
            (ReadSource::from_bytes(id, bytes.into()), size)
        };
        let open_view = |src: &ReadSource, size: u64| {
            let exp = Instant::now() + Duration::from_secs(60);
            DocumentView::open(src.grant(ReadPurpose::Open, 0..size, exp).unwrap()).unwrap()
        };
        let new_host = |script: &'static str| {
            Arc::new(ShellFault {
                script,
                revoke: CancelToken::new(),
                child_pid: AtomicU32::new(0),
            })
        };

        for (script, expected) in [
            ("printf 'UNKNOWN!'", Error::InvalidResult),
            (
                "printf 'IRISPDF1'; cat >/dev/null; printf '\\0\\0\\0\\0\\0\\0\\0\\0'; exit 17",
                Error::Render,
            ),
            ("printf 'IRISPDF1'; cat >/dev/null; exit 3", Error::Password),
            (
                "printf 'IRISPDF1'; cat >/dev/null; exit 4",
                Error::PageNumber,
            ),
            ("printf 'IRISPDF1'; cat >/dev/null; exit 5", Error::Size),
            (
                "printf 'IRISPDF1'; cat >/dev/null; printf '\\001\\0\\0\\0\\001\\0\\0\\0\\001\\0\\0\\0\\001\\0\\0\\0\\0\\0\\0\\0\\377\\377\\377\\377\\377'",
                Error::InvalidResult,
            ),
        ] {
            let (src, size) = make_source(1, b"%PDF-1.7\nfault-test".to_vec());
            let mut view = open_view(&src, size);
            let host = new_host(script);
            let req = view.request(PageTarget::First).unwrap();
            assert_eq!(
                Backend::new(host.clone()).render(&req).err(),
                Some(expected),
                "{script}"
            );
            assert_reaped(host.child_pid.load(Ordering::Acquire));
            assert!(view.page().is_none());
        }

        // Stalled child is killed and reaped immediately on either source or host revocation.
        for (revoke_source, expected) in [
            (true, Error::Read(ReadError::Revoked)),
            (false, Error::Render),
        ] {
            let (src, size) = make_source(1, b"%PDF-1.7\nfault-test".to_vec());
            let mut view = open_view(&src, size);
            let host = new_host("printf 'IRISPDF1'; cat >/dev/null; sleep 30");
            let req = view.request(PageTarget::First).unwrap();
            let started = Instant::now();
            std::thread::scope(|s| {
                s.spawn(|| {
                    while host.child_pid.load(Ordering::Acquire) == 0
                        && started.elapsed() < Duration::from_secs(2)
                    {
                        std::thread::park_timeout(Duration::from_millis(5));
                    }
                    std::thread::park_timeout(Duration::from_millis(80));
                    if revoke_source {
                        src.revoke_all();
                    } else {
                        host.revoke.cancel();
                    }
                });
                assert_eq!(
                    Backend::new(host.clone()).render(&req).err(),
                    Some(expected)
                );
            });
            assert!(started.elapsed() < Duration::from_secs(3));
            assert_reaped(host.child_pid.load(Ordering::Acquire));
        }

        // Large request (> pipe buffer): early exit preserves exact exit classification
        // despite BrokenPipe, and rogue stdout flood breaks pipe deadlock immediately.
        let mut large_bytes = vec![b'%'; 2 * 1024 * 1024];
        large_bytes[..9].copy_from_slice(b"%PDF-1.7\n");
        let (large_src, large_len) = make_source(2, large_bytes);
        for (script, expected) in [
            ("printf 'IRISPDF1'; exit 4", Error::PageNumber),
            ("printf 'IRISPDF1'; exit 3", Error::Password),
            (
                "printf 'IRISPDF1'; dd if=/dev/zero bs=65536 count=16 2>/dev/null",
                Error::InvalidResult,
            ),
        ] {
            let mut view = open_view(&large_src, large_len);
            let host = new_host(script);
            let req = view.request(PageTarget::First).unwrap();
            let t0 = Instant::now();
            assert_eq!(
                Backend::new(host.clone()).render(&req).err(),
                Some(expected),
                "{script}"
            );
            assert!(
                t0.elapsed() < Duration::from_secs(2),
                "deadlock: {:?}",
                t0.elapsed()
            );
            assert_reaped(host.child_pid.load(Ordering::Acquire));
        }
    }
}
