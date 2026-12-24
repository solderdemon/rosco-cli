//! The web server behind the panel. It turns away pages that are not its own:
//! any web site could otherwise connect to it and type into the console.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tungstenite::{Message, WebSocket};

use super::hub::{Hub, Outbox};

const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";

/// Nothing comes from the network.
const ASSETS: &[(&str, &str, &str)] = &[
    ("/", HTML, include_str!("../../panel/index.html")),
    ("/panel.css", CSS, include_str!("../../panel/panel.css")),
    ("/panel.js", JS, include_str!("../../panel/panel.js")),
    ("/player.js", JS, include_str!("../../panel/player.js")),
    (
        "/xterm.css",
        CSS,
        include_str!("../../panel/vendor/xterm.css"),
    ),
    ("/xterm.js", JS, include_str!("../../panel/vendor/xterm.js")),
    (
        "/addon-fit.js",
        JS,
        include_str!("../../panel/vendor/addon-fit.js"),
    ),
];

fn asset(path: &str) -> Option<(&'static str, &'static str)> {
    ASSETS
        .iter()
        .find(|(name, _, _)| *name == path)
        .map(|(_, kind, body)| (*kind, *body))
}

/// Tells an open page whether it is out of date.
pub fn page_version() -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    ASSETS.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

struct Request {
    path: String,
    query: String,
    host: Option<String>,
    origin: Option<String>,
    upgrade: bool,
    length: usize,
}

/// Only peeks, because the WebSocket library has to read the handshake itself.
fn peek_request(stream: &TcpStream) -> Result<Request> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut buffer = vec![0_u8; 16 * 1024];
    loop {
        let count = stream.peek(&mut buffer)?;
        let seen = &buffer[..count];
        if let Some(end) = seen.windows(4).position(|window| window == b"\r\n\r\n") {
            return parse_request(&String::from_utf8_lossy(&seen[..end]), end + 4)
                .context("not an HTTP request");
        }
        anyhow::ensure!(
            count > 0 && count < buffer.len() && Instant::now() < deadline,
            "no complete request"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn parse_request(head: &str, length: usize) -> Option<Request> {
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    if first.next()? != "GET" {
        return None;
    }
    let target = first.next()?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut request = Request {
        path: path.to_string(),
        query: query.to_string(),
        host: None,
        origin: None,
        upgrade: false,
        length,
    };
    for (name, value) in lines.filter_map(|line| line.split_once(':')) {
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "host" => request.host = Some(value.to_string()),
            "origin" => request.origin = Some(value.to_string()),
            "upgrade" => request.upgrade = value.eq_ignore_ascii_case("websocket"),
            _ => {}
        }
    }
    Some(request)
}

/// The host has to be ours, and for the WebSocket the origin too.
fn trusted(request: &Request, port: u16) -> bool {
    let Some(host) = &request.host else {
        return false;
    };
    let ours = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    if !ours.contains(host) {
        return false;
    }
    !request.upgrade || request.origin.as_deref() == Some(&format!("http://{host}"))
}

pub fn answer(mut stream: TcpStream, port: u16, hub: &Hub) -> Result<()> {
    if !stream
        .peer_addr()
        .is_ok_and(|peer: SocketAddr| peer.ip().is_loopback())
    {
        return Ok(());
    }
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let request = peek_request(&stream)?;

    if request.upgrade && request.path == "/ws" && trusted(&request, port) {
        return converse(stream, hub, request.query == "unused");
    }

    std::io::copy(
        &mut (&mut stream).take(request.length as u64),
        &mut std::io::sink(),
    )?;
    let (status, kind, body) = if !trusted(&request, port) {
        ("403 Forbidden", "text/plain", "Not this server's page.\n")
    } else if let Some((kind, body)) = asset(&request.path) {
        ("200 OK", kind, body)
    } else {
        ("404 Not Found", "text/plain", "Nothing here.\n")
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\n\
         Content-Type: {kind}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'self'; \
         style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; \
         connect-src 'self' ws://127.0.0.1:{port} ws://localhost:{port}; \
         base-uri 'none'; frame-ancestors 'none'\r\n\
         Connection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body.as_bytes())?;
    stream.flush()?;
    Ok(())
}

fn converse(stream: TcpStream, hub: &Hub, unused: bool) -> Result<()> {
    stream.set_nodelay(true)?;
    let mut socket = tungstenite::accept(stream)
        .map_err(|error| anyhow::anyhow!("panel handshake failed: {error}"))?;
    // One thread does both directions, so a read must not hold up a write.
    socket
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(1)))?;
    // A suspended page must not keep this thread forever.
    socket
        .get_ref()
        .set_write_timeout(Some(Duration::from_secs(10)))?;

    let outbox = hub.join(unused);
    let result = exchange(&mut socket, hub, &outbox);
    hub.leave(&outbox);
    result
}

fn exchange(socket: &mut WebSocket<TcpStream>, hub: &Hub, outbox: &Outbox) -> Result<()> {
    loop {
        let Some(messages) = outbox.take(Duration::from_millis(5)) else {
            return Ok(());
        };
        if !messages.is_empty() {
            for message in messages {
                socket.write(message)?;
            }
            socket.flush()?;
        }
        loop {
            match socket.read() {
                Ok(Message::Close(_)) => return Ok(()),
                Ok(message) => hub.receive(&message),
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    break;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(headers: &str) -> Request {
        let head = format!("GET /ws HTTP/1.1\r\n{headers}");
        parse_request(&head, 0).unwrap()
    }

    #[test]
    fn only_its_own_page_may_connect() {
        let ours = "Host: 127.0.0.1:6800\r\nUpgrade: websocket\r\nOrigin: http://127.0.0.1:6800";
        assert!(trusted(&request(ours), 6800));

        let elsewhere = "Host: 127.0.0.1:6800\r\nUpgrade: websocket\r\nOrigin: https://evil.test";
        assert!(!trusted(&request(elsewhere), 6800));

        let nobody = "Host: 127.0.0.1:6800\r\nUpgrade: websocket";
        assert!(!trusted(&request(nobody), 6800));
    }

    #[test]
    fn a_name_pointed_at_this_computer_is_turned_away() {
        assert!(!trusted(&request("Host: evil.test:6800"), 6800));
        assert!(trusted(&request("host: localhost:6800"), 6800));
    }
}
