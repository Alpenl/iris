//! Media inputs shared by the playback machine and headless mpv tests.
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use super::{ScopedPlayback, ScopedStream};
use crate::library::Kind;
use anyhow::Result;

/// A 2x2 YUV420 clip at 10 frames per second.
pub(super) fn tiny_y4m(frames: usize) -> Vec<u8> {
    format!(
        "YUV4MPEG2 W2 H2 F10:1 Ip A1:1 C420jpeg\n{}",
        "FRAME\nxxxxxx".repeat(frames)
    )
    .into_bytes()
}

#[derive(Default)]
pub(super) struct TestStream {
    url: String,
    pub(super) stops: AtomicUsize,
    pub(super) seeks: AtomicUsize,
}

impl TestStream {
    pub(super) fn new(url: &str) -> Arc<Self> {
        Arc::new(Self {
            url: url.into(),
            ..Self::default()
        })
    }

    pub(super) fn playback(self: Arc<Self>, title: &str) -> ScopedPlayback {
        ScopedPlayback {
            url: self.root_url().unwrap(),
            profile: None,
            kind: Kind::Video,
            title: title.into(),
            is_live: false,
            photo: None,
            attachments: Vec::new(),
            chapters: None,
            stream: self,
        }
    }
}

impl ScopedStream for TestStream {
    fn root_url(&self) -> Result<String> {
        Ok(self.url.clone())
    }
    fn is_cancelled(&self) -> bool {
        self.stops.load(Ordering::SeqCst) > 0
    }
    fn advance_seek(&self) -> Result<()> {
        self.seeks.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn stop(&self) {
        self.stops.fetch_add(1, Ordering::SeqCst);
    }
}

pub(super) struct LoopbackAssetServer {
    pub(super) url: String,
    stopped: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl LoopbackAssetServer {
    pub(super) fn start(body: Vec<u8>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&stopped);
        let worker = thread::spawn(move || {
            while !done.load(Ordering::Acquire) {
                let Ok((mut socket, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = socket.set_nonblocking(false);
                let _ = socket.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = socket.set_write_timeout(Some(Duration::from_secs(2)));
                let mut req = Vec::new();
                let mut byte = [0u8; 1];
                while !req.ends_with(b"\r\n\r\n") && req.len() < 8192 {
                    if socket.read_exact(&mut byte).is_err() {
                        break;
                    }
                    req.push(byte[0]);
                }
                let _ = write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(&body);
            }
        });
        Self {
            url: format!("http://{addr}/clip.y4m"),
            stopped,
            worker: Some(worker),
        }
    }
}

impl Drop for LoopbackAssetServer {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
