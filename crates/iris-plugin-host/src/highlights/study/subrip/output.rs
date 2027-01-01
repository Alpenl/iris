use std::io::{self, ErrorKind, Write};

fn timestamp(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// Encode one inert SubRip cue into caller-owned memory. This conveys no
/// right to open a file or to retrieve a plugin's transcript.
pub fn cue(bytes: &mut Vec<u8>, index: usize, start: u64, end: u64, text: &str) -> io::Result<()> {
    // A blank line would terminate the cue and could introduce another
    // timestamp. Do not silently trim, split or normalize the user's text.
    if start >= end || text.contains('\r') || text.split('\n').any(|line| line.trim().is_empty()) {
        return Err(ErrorKind::InvalidData.into());
    }
    write!(
        bytes,
        "{index}\n{} --> {}\n{text}\n\n",
        timestamp(start),
        timestamp(end)
    )
}

pub(super) fn advance(
    writer: &mut impl Write,
    bytes: &[u8],
    cursor: &mut usize,
) -> io::Result<bool> {
    if *cursor == bytes.len() {
        writer.flush()?;
        return Ok(true);
    }
    let rest = &bytes[*cursor..];
    let count = writer.write(rest)?;
    if count == 0 || count > rest.len() {
        return Err(ErrorKind::WriteZero.into());
    }
    *cursor += count;
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Slow {
        bytes: Vec<u8>,
        blocked: bool,
        stall: bool,
        flushes: usize,
    }

    impl Write for Slow {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.stall {
                return Ok(0);
            }
            self.blocked = !self.blocked;
            if self.blocked {
                return Err(ErrorKind::WouldBlock.into());
            }
            let n = buf.len().min(2);
            self.bytes.extend_from_slice(&buf[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            if self.flushes == 1 {
                Err(ErrorKind::Interrupted.into())
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn original_intervals_survive_short_writes_and_deferred_flush() {
        let mut bytes = Vec::new();
        cue(&mut bytes, 1, 1250, 1750, "标记一").unwrap();
        cue(&mut bytes, 2, 3250, 3750, "标记三\nsecond line").unwrap();
        let expected = "1\n00:00:01,250 --> 00:00:01,750\n标记一\n\n2\n00:00:03,250 --> 00:00:03,750\n标记三\nsecond line\n\n";
        let mut writer = Slow::default();
        let mut cursor = 0;
        for _ in 0..200 {
            match advance(&mut writer, &bytes, &mut cursor) {
                Ok(true) => break,
                Ok(false) => assert_eq!(writer.bytes, expected.as_bytes()[..cursor]),
                Err(error) => assert!(matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::Interrupted
                )),
            }
        }
        assert_eq!(writer.bytes, expected.as_bytes());
        assert_eq!(writer.flushes, 2);
    }

    #[test]
    fn extra_cues_and_stalled_writers_do_not_report_success() {
        let mut bytes = Vec::new();
        for text in [
            "",
            "x\n",
            "x\n \nsecond",
            "x\r\ny",
            "tag\n\n2\n00:00:09,000 --> 00:00:10,000",
        ] {
            assert!(cue(&mut bytes, 1, 500, 510, text).is_err());
        }
        assert!(bytes.is_empty());
        let mut writer = Slow {
            stall: true,
            ..Slow::default()
        };
        let mut cursor = 0;
        assert_eq!(
            advance(&mut writer, b"text", &mut cursor)
                .unwrap_err()
                .kind(),
            ErrorKind::WriteZero
        );
        assert_eq!(cursor, 0);
    }
}
