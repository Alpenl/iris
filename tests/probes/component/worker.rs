//! M0-6e test fixture only. Convert a fixed 2×2 RGB tile to a binary graymap.
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::process::ExitCode;
use std::time::Duration;

fn access<T>(result: &io::Result<T>) -> u8 {
    match result {
        Ok(_) => b'A',
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => b'D',
        #[cfg(windows)]
        Err(e) if e.raw_os_error() == Some(10013) => b'D', // Winsock WSAEACCES
        Err(_) => b'?', // Missing files, refused connections etc. cannot prove isolation.
    }
}

fn main() -> io::Result<ExitCode> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().expect("test case");
    let port: u16 = args.next().expect("local port").parse().expect("test port");
    #[cfg(windows)]
    let udp = {
        let target: u16 = args.next().expect("UDP port").parse().expect("test port");
        // A successful send only reports acceptance by the local stack.
        // The parent checks delivery independently, before granting input.
        let sent = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|socket| socket.send_to(b"W", (Ipv4Addr::LOCALHOST, target)));
        if matches!(sent, Ok(n) if n != 1) {
            b'?'
        } else {
            access(&sent)
        }
    };
    let network =
        TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_secs(1));
    let tcp = access(&network);
    #[cfg(windows)]
    let tcp = if matches!(&network, Err(e) if e.kind() == io::ErrorKind::TimedOut) {
        b'T' // A time limit is not a denial. The parent must check policy and both endpoints.
    } else {
        tcp
    };
    let permissions = [
        access(&File::open("neighbor")),
        access(&OpenOptions::new().write(true).open("neighbor")),
        tcp,
    ];
    let mut out = io::stdout().lock();
    out.write_all(&permissions)?;
    #[cfg(windows)]
    out.write_all(&[udp])?;
    out.flush()?;
    #[cfg(windows)]
    let await_grant = matches!(&permissions, b"DDD" | b"DDT") && matches!(udp, b'D' | b'A');
    #[cfg(not(windows))]
    let await_grant = &permissions == b"DDD";
    if mode == "control" || !await_grant {
        return Ok(ExitCode::SUCCESS);
    }

    let mut rgb = Vec::new();
    if io::stdin().take(13).read_to_end(&mut rgb)? != 12 {
        return Ok(ExitCode::from(2));
    }
    match mode.as_str() {
        "wait" => {
            out.write_all(b"W")?;
            out.flush()?;
            std::thread::sleep(Duration::from_secs(30));
            return Ok(ExitCode::from(3));
        }
        "partial" => {
            out.write_all(b"P5\n")?;
            return Ok(ExitCode::from(17));
        }
        "overrun" => out.write_all(&[0; 16])?,
        "short" => out.write_all(b"P5\n")?,
        "malformed" => out.write_all(&[0; 15])?,
        "convert" => {
            out.write_all(b"P5\n2 2\n255\n")?;
            for pixel in rgb.as_chunks::<3>().0 {
                let [r, g, b] = pixel.map(u16::from);
                out.write_all(&[((77 * r + 150 * g + 29 * b) >> 8) as u8])?;
            }
        }
        _ => return Ok(ExitCode::from(4)),
    }
    Ok(ExitCode::SUCCESS)
}
