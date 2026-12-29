//! One process per page. The managed caller drives bounded I/O and reaps
//! the process on every return path, including cancellation or bad output.
use super::{
    ApprovedPdfHost,
    record::{self, MAX_CHUNK, MAX_EDGE, MAX_PAGES, READY},
};
use iris_app::document::{DocumentError as Error, PageRequest, PageText, RenderedPage};
use iris_base::rt::Deadline;
use std::{
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    process::Child,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(12);
const POLL: Duration = Duration::from_millis(15);
const MEMORY: u64 = 384 << 20;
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
        let (stream, channel) = UnixStream::pair().map_err(|_| Error::Render)?;
        stream
            .set_read_timeout(Some(POLL))
            .map_err(|_| Error::Render)?;
        stream
            .set_write_timeout(Some(POLL))
            .map_err(|_| Error::Render)?;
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
    child: Child,
    request: &'a PageRequest,
    backend: &'a Backend,
    deadline: Deadline,
    stream: UnixStream,
}

impl Drop for Job<'_> {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

/// Darwin rusage_info_v0. Observe only the child we own, before reaping.
fn memory(pid: u32) -> io::Result<u64> {
    #[repr(C)]
    #[derive(Default)]
    struct Usage {
        uuid: [u8; 16],
        counters: [u64; 6],
        resident: u64,
        footprint: u64,
        times: [u64; 2],
    }
    unsafe extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, usage: *mut Usage) -> i32;
    }
    let mut usage = Usage::default();
    // SAFETY: RUSAGE_INFO_V0 writes exactly the SDK structure above.
    if unsafe { proc_pid_rusage(pid as i32, 0, &mut usage) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(usage.resident.max(usage.footprint))
}

impl Job<'_> {
    fn check(&mut self) -> Result<bool, Error> {
        self.request.check()?;
        if !self.backend.active() || self.deadline.is_expired() {
            return Err(Error::Render);
        }
        let status = match self.child.try_wait().map_err(|_| Error::Render)? {
            Some(status) => status,
            None => match memory(self.child.id()) {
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
        match status.code() {
            Some(0) => Ok(true),
            Some(code) if code == i32::from(record::PASSWORD) => Err(Error::Password),
            Some(code) if code == i32::from(record::PAGE_NUMBER) => Err(Error::PageNumber),
            Some(code) if code == i32::from(record::SIZE) => Err(Error::Size),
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
        mut operation: impl FnMut(&mut UnixStream) -> io::Result<usize>,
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

    fn send(&mut self, mut data: &[u8]) -> Result<(), Error> {
        while !data.is_empty() {
            let count = self.io(|stream| stream.write(data))?;
            if count == 0 {
                return Err(Error::Render);
            }
            data = &data[count..];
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
        self.stream
            .shutdown(Shutdown::Write)
            .map_err(|_| Error::Render)?;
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
    use iris_base::rt::CancelToken;

    #[test]
    fn a_backend_allows_only_two_active_jobs_and_honors_revocation() {
        struct Deny(CancelToken);
        impl ApprovedPdfHost for Deny {
            fn revocation(&self) -> &CancelToken {
                &self.0
            }
            fn launch(&self, _: UnixStream, _: Deadline) -> io::Result<Child> {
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
}
