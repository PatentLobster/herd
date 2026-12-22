//! Ask a loopback port who it is: `GET /_/id`. `check`, `doctor` and `serve` (when the port is
//! taken) use it to tell this store's server from something else.
//!
//! This is the crate's only outgoing connection, and its address is the loopback constant.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// Nothing accepted the connection.
    Nothing,
    /// Something answered that is not an `artifacts` server.
    Other,
    /// An `artifacts` server, with the version and store id it reported.
    Artifacts { version: String, store_id: String },
}

pub fn ask(port: u16) -> Probe {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
        return Probe::Nothing;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let request = format!("GET /_/id HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return Probe::Other;
    }
    let mut answer = Vec::new();
    let _ = stream.take(4096).read_to_end(&mut answer);
    let text = String::from_utf8_lossy(&answer);
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return Probe::Other;
    };
    let mut words = body.split_whitespace();
    match (head.starts_with("HTTP/1.1 200"), words.next(), words.next(), words.next()) {
        (true, Some("artifacts"), Some(version), Some(id)) => {
            Probe::Artifacts { version: version.to_string(), store_id: id.to_string() }
        }
        _ => Probe::Other,
    }
}
