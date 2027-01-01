//! Offline CPU probe. Only the harness supplies bytes through stdin.
//! Two bounded passes keep even large embeddings out of the process heap.
#![forbid(unsafe_code)]

#[path = "../../../crates/iris-plugin-host/src/jobs/schedule.rs"]
mod schedule;

use schedule::{Pressure, Priority};
use std::{
    fs::File,
    io::{self, ErrorKind, Read, Write},
    time::{SystemTime, UNIX_EPOCH},
};

const BLOCK: usize = 1 << 20;
const WORD: usize = 512;
const INVALID: ErrorKind = ErrorKind::InvalidData;

fn require(ok: bool) -> io::Result<()> {
    if ok { Ok(()) } else { Err(INVALID.into()) }
}

fn now() -> io::Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| INVALID)?
        .as_nanos()
        .try_into()
        .map_err(|_| INVALID.into())
}

/// Canonical binary word2vec rows. No code, URLs, sidecars or text output.
/// The first pass validates every row and obtains the selected vector. Only
/// the second pass computes cosine neighbours, excluding the query itself.
struct Search {
    rows: u64,
    width: usize,
    query: u64,
    vector: Vec<f64>,
    partial: Vec<u8>,
    row: u64,
    best: Option<(u64, f64)>,
}

impl Search {
    fn scan(&mut self, bytes: &[u8], infer: bool) -> io::Result<()> {
        self.partial.extend_from_slice(bytes);
        let mut tail = self.partial.as_slice();
        while !tail.is_empty() {
            let Some(n) = tail.iter().take(WORD + 1).position(|&b| b == b' ') else {
                require(tail.len() <= WORD)?;
                break;
            };
            let end = n + 1 + 4 * self.width;
            if tail.len() <= end {
                break;
            }
            let word = std::str::from_utf8(&tail[..n]).map_err(|_| INVALID)?;
            require(
                n > 0
                    && !word.chars().any(|c| c.is_whitespace() || c.is_control())
                    && tail[end] == b'\n'
                    && self.row < self.rows,
            )?;
            let mut squared = 0.0;
            let mut dot = 0.0;
            for (j, &raw) in tail[n + 1..end].as_chunks::<4>().0.iter().enumerate() {
                let value = f64::from(f32::from_le_bytes(raw));
                squared += value * value;
                if infer {
                    dot += self.vector[j] * value;
                } else if self.row == self.query {
                    self.vector[j] = value;
                }
            }
            require(squared.is_finite() && squared > 0.0)?;
            if infer && self.row != self.query {
                let score = (dot / squared.sqrt()).clamp(-1.0, 1.0);
                if self.best.is_none_or(|(_, old)| score > old) {
                    self.best = Some((self.row, score));
                }
            } else if !infer && self.row == self.query {
                let norm = squared.sqrt();
                self.vector.iter_mut().for_each(|x| *x /= norm);
            }
            self.row += 1;
            tail = &tail[end + 1..];
        }
        let consumed = self.partial.len() - tail.len();
        self.partial.drain(..consumed);
        Ok(())
    }
}

fn main() -> io::Result<()> {
    // Refuse any model input if the independently created private neighbour
    // is readable, or if its absence makes the isolation check ambiguous.
    require(File::open("neighbor").is_err_and(|e| e.kind() == ErrorKind::PermissionDenied))?;
    let (mut input, mut output) = (io::stdin().lock(), io::stdout().lock());
    let mut args = std::env::args().skip(1);
    let mut number = || -> io::Result<u64> {
        args.next()
            .ok_or(INVALID)?
            .parse()
            .map_err(|_| INVALID.into())
    };
    let (size, rows, width, query, priority) =
        (number()?, number()?, number()?, number()?, number()?);
    require(
        (1..=8 << 30).contains(&size)
            && rows >= 2
            && (1..=4096).contains(&width)
            && query < rows
            && priority <= 1
            && args.next().is_none(),
    )?;
    let priority = if priority == 0 {
        Priority::Foreground
    } else {
        Priority::Background
    };
    let mut search = Search {
        rows,
        width: width as usize,
        query,
        vector: vec![0.0; width as usize],
        partial: Vec::with_capacity(BLOCK + WORD + 2 + 4 * width as usize),
        row: 0,
        best: None,
    };
    let mut block = vec![0; BLOCK];
    let mut command = [0];
    output.write_all(b"D")?;
    output.flush()?;
    for infer in [false, true] {
        let mut remaining = size;
        search.row = 0;
        while remaining != 0 {
            input.read_exact(&mut command)?;
            let pressure = match command[0] {
                b'P' => Pressure::Playback,
                b'I' => Pressure::Interactive,
                b'R' => Pressure::Idle,
                _ => return Err(INVALID.into()),
            };
            if pressure.next_ready([Some(priority)].into_iter()).is_none() {
                output.write_all(b"W")?;
                output.flush()?;
                continue;
            }
            output.write_all(b"R")?;
            output.flush()?;
            let count = remaining.min(BLOCK as u64) as usize;
            input.read_exact(&mut block[..count])?;
            output.write_all(b"A")?;
            output.flush()?;
            input.read_exact(&mut command)?;
            require(command == [b'G'])?;
            let start = now()?;
            search.scan(&block[..count], infer)?;
            let stop = now()?;
            remaining -= count as u64;
            let done = remaining == 0;
            if done {
                require(search.row == rows && search.partial.is_empty())?;
            }
            let (best, score) = if infer && done {
                search.best.ok_or(INVALID)?
            } else {
                (0, 0.0)
            };
            output.write_all(&search.row.to_le_bytes())?;
            output.write_all(&best.to_le_bytes())?;
            output.write_all(&score.to_le_bytes())?;
            output.write_all(&start.to_le_bytes())?;
            output.write_all(&stop.to_le_bytes())?;
            output.flush()?;
        }
    }
    input.read_exact(&mut command)?;
    require(command == [b'Q'])
}
