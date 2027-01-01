//! Test fixtures only. Probe adjacent access and loopback before waiting for
//! pixels. The parent verifies the receipt and independent endpoint evidence.
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::net::{Ipv4Addr, TcpStream};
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

pub fn granted(mode: &str, mut args: impl Iterator<Item = String>) -> io::Result<bool> {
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
    Ok(mode != "control" && await_grant)
}
