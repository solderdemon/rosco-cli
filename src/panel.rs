//! The panel: a page in the browser showing what the expansion cards do.
//!
//! The emulator runs without a window or a sound device. A script inside it
//! (`panel/bridge.lua`) passes the picture, the sound and the pins to this
//! process over a socket, and this process serves the page and passes them
//! on over a WebSocket. Clicks on the page travel the same way back.
//!
//! The server listens on the loopback only, and turns away pages that are
//! not its own: a web site the user happens to visit could otherwise connect
//! to it and type into the console.

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::json;
use tungstenite::{Bytes, Message, WebSocket};

/// Always tried first, so a page left open from the last run finds this one.
pub const DEFAULT_PORT: u16 = 6800;

/// How long a page left open gets to find the new run before another opens.
const REJOIN_GRACE: Duration = Duration::from_secs(1);

/// How much of the console a page that connects late is shown.
const BACKLOG: usize = 64 * 1024;
/// Sound a page has not taken by now is late, and is dropped.
const MAX_AUDIO: usize = 16;
/// A page this far behind on everything else has stopped reading.
const MAX_QUEUE: usize = 4096;
/// The largest thing the emulator sends is a picture of a few megabytes.
const MAX_MESSAGE: usize = 32 * 1024 * 1024;

/// What the page says about the run.
#[derive(Clone, Debug, Default)]
pub struct About {
    pub project: String,
    pub machine: String,
    pub cards: Vec<String>,
}

pub struct Panel {
    hub: Arc<Hub>,
    port: u16,
}

impl Panel {
    /// Starts serving the page. `port` is the only one tried when it is
    /// given; otherwise any free one does if the usual one is taken.
    pub fn serve(about: &About, port: Option<u16>) -> Result<Self> {
        let listener = match port {
            Some(port) => TcpListener::bind((Ipv4Addr::LOCALHOST, port))
                .with_context(|| format!("could not serve the panel on port {port}"))?,
            None => TcpListener::bind((Ipv4Addr::LOCALHOST, DEFAULT_PORT))
                .or_else(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))
                .context("could not open a local port for the panel")?,
        };
        let port = listener
            .local_addr()
            .context("could not determine the panel's port")?
            .port();

        let hub = Arc::new(Hub::new(about));
        let serving = hub.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let hub = serving.clone();
                std::thread::spawn(move || {
                    // A page going away mid-request is nobody's problem.
                    let _ = answer(stream, port, &hub);
                });
            }
        });
        Ok(Self { hub, port })
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }

    /// Connects the page to a running emulator: its console, and the bridge
    /// the cards' output arrives over.
    pub fn attach(&self, console: TcpStream, bridge: TcpStream) -> Result<()> {
        let commands = bridge
            .try_clone()
            .context("could not clone the panel's connection to the emulator")?;
        {
            let mut inner = self.hub.lock();
            inner.console = Some(console);
            inner.commands = Some(commands);
        }
        let hub = self.hub.clone();
        std::thread::spawn(move || {
            let _ = relay(bridge, &hub);
        });
        Ok(())
    }

    /// Wraps the console so that the page sees what the terminal does.
    pub fn tee(&self, console: TcpStream) -> Tee {
        Tee {
            console,
            hub: self.hub.clone(),
        }
    }

    /// Opens the page, unless one from an earlier run is there already and in
    /// use. One nobody is looking at gives way to the new one.
    pub fn open_in_browser(&self) {
        let hub = self.hub.clone();
        let url = self.url();
        std::thread::spawn(move || {
            std::thread::sleep(REJOIN_GRACE);
            if hub.make_way() {
                open(&url);
            }
        });
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.hub.publish(Out::Text(json!({"type": "ended"})));
        // The process is about to exit and take the pages' threads with it.
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn open(url: &str) {
    let mut command = if cfg!(target_os = "macos") {
        Command::new("open")
    } else if cfg!(windows) {
        let mut command = Command::new("rundll32");
        command.arg("url.dll,FileProtocolHandler");
        command
    } else {
        Command::new("xdg-open")
    };
    // The address has been printed, so a system with no browser to open is
    // not worth a second message.
    let _ = command
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

pub struct Tee {
    console: TcpStream,
    hub: Arc<Hub>,
}

impl Read for Tee {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.console.read(buffer)?;
        if count > 0 {
            self.hub.publish(Out::Console(buffer[..count].to_vec()));
        }
        Ok(count)
    }
}

/// Something for the pages.
enum Out {
    Text(serde_json::Value),
    Console(Vec<u8>),
    Picture(Vec<u8>),
    /// Sound to play, or to draw.
    Samples(u8, Vec<u8>),
}

struct Hub {
    inner: Mutex<Inner>,
}

struct Inner {
    clients: Vec<Arc<Outbox>>,
    /// Whether a new page has been opened in place of the unused ones.
    replaced: bool,
    /// Everything a page needs to catch up with a run already going.
    hello: Message,
    machine: Option<Message>,
    pins: Option<Message>,
    picture: Option<Message>,
    backlog: Vec<u8>,
    ended: bool,
    console: Option<TcpStream>,
    commands: Option<TcpStream>,
}

impl Hub {
    fn new(about: &About) -> Self {
        let session = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_millis() as u64);
        let hello = json!({
            "type": "hello",
            "version": page_version(),
            "session": session,
            "project": about.project,
            "machine": about.machine,
            "cards": about.cards,
        });
        Self {
            inner: Mutex::new(Inner {
                clients: Vec::new(),
                replaced: false,
                hello: text(&hello),
                machine: None,
                pins: None,
                picture: None,
                backlog: Vec::new(),
                ended: false,
                console: None,
                commands: None,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Nothing leaves this half-changed, so a thread that panicked while
        // holding it is no reason for the others to.
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn publish(&self, out: Out) {
        let mut inner = self.lock();
        let (slot, message) = match out {
            Out::Text(value) => {
                let message = text(&value);
                match value["type"].as_str() {
                    Some("machine") => inner.machine = Some(message.clone()),
                    Some("pins") => inner.pins = Some(message.clone()),
                    Some("ended") => inner.ended = true,
                    _ => {}
                }
                (Slot::Queue, message)
            }
            Out::Console(bytes) => {
                inner.backlog.extend_from_slice(&bytes);
                if inner.backlog.len() > BACKLOG {
                    let excess = inner.backlog.len() - BACKLOG;
                    inner.backlog.drain(..excess);
                }
                (Slot::Queue, tagged(b'C', &bytes))
            }
            Out::Picture(bytes) => {
                let message = Message::Binary(Bytes::from(bytes));
                inner.picture = Some(message.clone());
                (Slot::Picture, message)
            }
            Out::Samples(kind, bytes) => (Slot::Audio, tagged(kind, &bytes)),
        };
        for client in &inner.clients {
            client.push(slot, message.clone());
        }
    }

    /// Adds a page, with everything it missed already waiting for it.
    fn join(&self, unused: bool) -> Arc<Outbox> {
        let outbox = Arc::new(Outbox {
            unused,
            ..Outbox::default()
        });
        let mut inner = self.lock();
        if unused && inner.replaced {
            outbox.push(Slot::Queue, replaced());
            return outbox;
        }
        outbox.push(Slot::Queue, inner.hello.clone());
        for message in [&inner.machine, &inner.pins].into_iter().flatten() {
            outbox.push(Slot::Queue, message.clone());
        }
        if !inner.backlog.is_empty() {
            outbox.push(Slot::Queue, tagged(b'C', &inner.backlog));
        }
        if let Some(picture) = &inner.picture {
            outbox.push(Slot::Picture, picture.clone());
        }
        if inner.ended {
            outbox.push(Slot::Queue, text(&json!({"type": "ended"})));
        }
        inner.clients.push(outbox.clone());
        outbox
    }

    /// Whether a page has to be opened, because none is in use. The unused
    /// ones, also those still to come, are told that they are replaced.
    fn make_way(&self) -> bool {
        let mut inner = self.lock();
        if inner.clients.iter().any(|client| !client.unused) {
            return false;
        }
        inner.replaced = true;
        for client in inner.clients.drain(..) {
            client.push(Slot::Queue, replaced());
        }
        true
    }

    fn leave(&self, outbox: &Arc<Outbox>) {
        self.lock()
            .clients
            .retain(|client| !Arc::ptr_eq(client, outbox));
    }

    fn receive(&self, message: &Message) {
        let inner = self.lock();
        match message {
            // Keys typed into the page's console.
            Message::Binary(bytes) => {
                if let Some(mut console) = inner.console.as_ref() {
                    let _ = console.write_all(bytes);
                }
            }
            Message::Text(text) => {
                if let Some(line) = command(text)
                    && let Some(mut commands) = inner.commands.as_ref()
                {
                    let _ = commands.write_all(line.as_bytes());
                }
            }
            _ => {}
        }
    }
}

/// What the page asks of the machine, as the line the bridge understands:
/// `{"pin": 3, "ground": true}`, `{"key": 28, "down": true}` with a PS/2 scan
/// code, or `{"mouse": [5, -2, 1]}` with the movement and the buttons held.
fn command(text: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    if let Some(pin) = value["pin"].as_u64() {
        let ground = value["ground"].as_bool()?;
        return (pin < 32).then(|| format!("P{pin} {}\n", u8::from(ground)));
    }
    if let Some(key) = value["key"].as_u64() {
        let down = value["down"].as_bool()?;
        return (key < 0x200).then(|| format!("K{key} {}\n", u8::from(down)));
    }
    let mouse = value["mouse"].as_array()?;
    let [x, y, buttons] = mouse.as_slice() else {
        return None;
    };
    let movement = |value: &serde_json::Value| Some(value.as_i64()?.clamp(-4096, 4096));
    let buttons = buttons.as_u64().filter(|buttons| *buttons < 8)?;
    Some(format!("M{} {} {buttons}\n", movement(x)?, movement(y)?))
}

fn replaced() -> Message {
    text(&json!({"type": "replaced"}))
}

fn text(value: &serde_json::Value) -> Message {
    Message::text(value.to_string())
}

fn tagged(kind: u8, payload: &[u8]) -> Message {
    let mut bytes = Vec::with_capacity(payload.len() + 1);
    bytes.push(kind);
    bytes.extend_from_slice(payload);
    Message::Binary(Bytes::from(bytes))
}

#[derive(Clone, Copy)]
enum Slot {
    Queue,
    Audio,
    Picture,
}

/// What one page has yet to be sent.
///
/// A page that cannot keep up misses pictures and sound rather than falling
/// further and further behind; the console and the pins it gets in full.
#[derive(Default)]
struct Outbox {
    /// A page left open from an earlier run that nobody sees or hears.
    unused: bool,
    pending: Mutex<Pending>,
    ready: Condvar,
}

#[derive(Default)]
struct Pending {
    queue: VecDeque<Message>,
    audio: VecDeque<Message>,
    picture: Option<Message>,
    overrun: bool,
}

impl Outbox {
    fn push(&self, slot: Slot, message: Message) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match slot {
            Slot::Queue if pending.queue.len() >= MAX_QUEUE => pending.overrun = true,
            Slot::Queue => pending.queue.push_back(message),
            Slot::Audio => {
                if pending.audio.len() >= MAX_AUDIO {
                    pending.audio.pop_front();
                }
                pending.audio.push_back(message);
            }
            Slot::Picture => pending.picture = Some(message),
        }
        self.ready.notify_one();
    }

    /// Everything waiting, or nothing if nothing turns up in `wait`; `None`
    /// once the page is too far behind to be worth keeping.
    fn take(&self, wait: Duration) -> Option<Vec<Message>> {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (mut pending, _) = self
            .ready
            .wait_timeout_while(pending, wait, |pending| {
                pending.queue.is_empty()
                    && pending.audio.is_empty()
                    && pending.picture.is_none()
                    && !pending.overrun
            })
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if pending.overrun {
            return None;
        }
        let mut messages: Vec<Message> = pending.queue.drain(..).collect();
        messages.extend(pending.audio.drain(..));
        messages.extend(pending.picture.take());
        Some(messages)
    }
}

/// Takes what the emulator's end of the bridge sends until it goes away.
fn relay(mut bridge: TcpStream, hub: &Hub) -> Result<()> {
    let mut payload = Vec::new();
    loop {
        let mut header = [0_u8; 5];
        bridge.read_exact(&mut header)?;
        let length = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
        anyhow::ensure!(length <= MAX_MESSAGE, "implausible message from the bridge");
        payload.resize(length, 0);
        bridge.read_exact(&mut payload)?;

        match header[0] {
            b'H' => {
                let lines = String::from_utf8_lossy(&payload);
                let rate = lines
                    .lines()
                    .find_map(|line| line.strip_prefix("sample_rate="))
                    .and_then(|rate| rate.parse::<u32>().ok())
                    .unwrap_or(48_000);
                hub.publish(Out::Text(json!({"type": "machine", "sampleRate": rate})));
            }
            b'V' => {
                if let Some(picture) = encode_picture(&payload) {
                    hub.publish(Out::Picture(picture));
                }
            }
            kind @ (b'A' | b'S') => hub.publish(Out::Samples(kind, payload.clone())),
            b'G' if payload.len() == 36 => {
                let bits = String::from_utf8_lossy(&payload);
                hub.publish(Out::Text(json!({
                    "type": "pins",
                    "levels": bits[..32],
                    "outputs": bits[32..],
                })));
            }
            b'T' => {
                let percent = String::from_utf8_lossy(&payload)
                    .parse::<u32>()
                    .unwrap_or(0);
                hub.publish(Out::Text(json!({"type": "speed", "percent": percent})));
            }
            _ => {}
        }
    }
}

/// Packs a picture for the page: at 60 a second, the four bytes per pixel the
/// emulator uses would be 70 MB/s for a card that only has black and white.
///
/// ```text
/// 'V', bits per pixel (1, 8 or 24), u16 width, u16 height, u16 colours,
/// 3 bytes per colour, pixels - 1 bit ones padded to a byte on every line
/// ```
fn encode_picture(payload: &[u8]) -> Option<Vec<u8>> {
    let (size, pixels) = payload.split_at_checked(4)?;
    let width = u16::from_le_bytes([size[0], size[1]]);
    let height = u16::from_le_bytes([size[2], size[3]]);
    let count = usize::from(width) * usize::from(height);
    if count == 0 || pixels.len() != count * 4 {
        return None;
    }

    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut indexed = Vec::with_capacity(count);
    // Neighbours are mostly the same colour, so the last answer usually
    // holds for the next pixel too.
    let mut last: Option<([u8; 3], u8)> = None;
    for pixel in pixels.chunks_exact(4) {
        // 0xAARRGGBB in memory order.
        let colour = [pixel[2], pixel[1], pixel[0]];
        let index = match last {
            Some((seen, index)) if seen == colour => index,
            _ => match palette.iter().position(|known| *known == colour) {
                Some(index) => index as u8,
                None if palette.len() < 256 => {
                    palette.push(colour);
                    (palette.len() - 1) as u8
                }
                None => return Some(encode_true_colour(width, height, pixels)),
            },
        };
        last = Some((colour, index));
        indexed.push(index);
    }

    let bits = if palette.len() <= 2 { 1 } else { 8 };
    let mut out = picture_header(bits, width, height, palette.len() as u16);
    out.extend(palette.iter().flatten());
    if bits == 8 {
        out.extend_from_slice(&indexed);
    } else {
        for line in indexed.chunks_exact(usize::from(width)) {
            out.extend(line.chunks(8).map(|byte| {
                byte.iter()
                    .enumerate()
                    .fold(0, |packed, (bit, index)| packed | (index << (7 - bit)))
            }));
        }
    }
    Some(out)
}

fn encode_true_colour(width: u16, height: u16, pixels: &[u8]) -> Vec<u8> {
    let mut out = picture_header(24, width, height, 0);
    for pixel in pixels.chunks_exact(4) {
        out.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
    }
    out
}

fn picture_header(bits: u8, width: u16, height: u16, colours: u16) -> Vec<u8> {
    let mut out = vec![b'V', bits];
    for value in [width, height, colours] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";

/// The page and everything it loads. Nothing comes from the network, so the
/// panel works without one.
const ASSETS: &[(&str, &str, &str)] = &[
    ("/", HTML, include_str!("../panel/index.html")),
    ("/panel.css", CSS, include_str!("../panel/panel.css")),
    ("/panel.js", JS, include_str!("../panel/panel.js")),
    ("/player.js", JS, include_str!("../panel/player.js")),
    ("/xterm.css", CSS, include_str!("../panel/vendor/xterm.css")),
    ("/xterm.js", JS, include_str!("../panel/vendor/xterm.js")),
    (
        "/addon-fit.js",
        JS,
        include_str!("../panel/vendor/addon-fit.js"),
    ),
];

fn asset(path: &str) -> Option<(&'static str, &'static str)> {
    ASSETS
        .iter()
        .find(|(name, _, _)| *name == path)
        .map(|(_, kind, body)| (*kind, *body))
}

/// Tells an open page whether it is still the one this program serves.
fn page_version() -> String {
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
    /// How many bytes the request took.
    length: usize,
}

/// Looks at a request without taking it off the socket, because a WebSocket
/// handshake has to be read by the library that answers it.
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

/// Whether a request is for this server under its own name, and for the
/// WebSocket also from its own page.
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

fn answer(mut stream: TcpStream, port: u16, hub: &Hub) -> Result<()> {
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

/// One page's connection, until the page goes away.
fn converse(stream: TcpStream, hub: &Hub, unused: bool) -> Result<()> {
    stream.set_nodelay(true)?;
    let mut socket = tungstenite::accept(stream)
        .map_err(|error| anyhow::anyhow!("panel handshake failed: {error}"))?;
    // One thread does both directions, so a read must not hold up a write.
    socket
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(1)))?;
    // A page that was suspended must not keep this thread forever.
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

    fn picture(width: u16, height: u16, colours: &[u32]) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&width.to_le_bytes());
        payload.extend_from_slice(&height.to_le_bytes());
        for colour in colours {
            payload.extend_from_slice(&colour.to_le_bytes());
        }
        payload
    }

    #[test]
    fn a_black_and_white_picture_takes_a_bit_a_pixel() {
        let (black, white) = (0xff00_0000, 0xffff_ffff);
        let mut line = vec![black; 10];
        line[1] = white;
        line[9] = white;
        let encoded = encode_picture(&picture(10, 1, &line)).unwrap();
        assert_eq!(encoded[..8], [b'V', 1, 10, 0, 1, 0, 2, 0]);
        assert_eq!(encoded[8..14], [0, 0, 0, 255, 255, 255]);
        assert_eq!(encoded[14..], [0b0100_0000, 0b0100_0000]);
    }

    #[test]
    fn colours_keep_their_order_and_their_channels() {
        let encoded =
            encode_picture(&picture(3, 1, &[0xff11_2233, 0xff44_5566, 0xff77_8899])).unwrap();
        assert_eq!(encoded[..8], [b'V', 8, 3, 0, 1, 0, 3, 0]);
        assert_eq!(
            encoded[8..17],
            [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99]
        );
        assert_eq!(encoded[17..], [0, 1, 2]);
    }

    #[test]
    fn more_than_a_palette_of_colours_is_sent_as_it_is() {
        let colours: Vec<u32> = (0..300).collect();
        let encoded = encode_picture(&picture(300, 1, &colours)).unwrap();
        assert_eq!(encoded[1], 24);
        assert_eq!(encoded.len(), 8 + 300 * 3);
    }

    #[test]
    fn a_picture_of_the_wrong_size_is_not_sent() {
        assert!(encode_picture(&picture(2, 2, &[0, 0, 0])).is_none());
        assert!(encode_picture(&[1, 0]).is_none());
    }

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

    #[test]
    fn commands_are_checked_before_they_are_passed_on() {
        for (text, line) in [
            (r#"{"pin": 31, "ground": true}"#, Some("P31 1\n")),
            (r#"{"pin": 32, "ground": true}"#, None),
            (r#"{"pin": 1}"#, None),
            (r#"{"key": 373, "down": false}"#, Some("K373 0\n")),
            (r#"{"key": 512, "down": true}"#, None),
            (r#"{"mouse": [5, -99999, 1]}"#, Some("M5 -4096 1\n")),
            (r#"{"mouse": [5, 0, 8]}"#, None),
            (r#"{"mouse": [5, "0\nP1 1", 0]}"#, None),
            ("P1 1", None),
        ] {
            assert_eq!(command(text).as_deref(), line, "{text}");
        }
    }

    #[test]
    fn a_slow_page_misses_pictures_but_not_the_console() {
        let outbox = Outbox::default();
        for index in 0..100_u8 {
            outbox.push(Slot::Queue, tagged(b'C', &[index]));
            outbox.push(Slot::Audio, tagged(b'A', &[index]));
            outbox.push(Slot::Picture, tagged(b'V', &[index]));
        }
        let messages = outbox.take(Duration::ZERO).unwrap();
        assert_eq!(messages.len(), 100 + MAX_AUDIO + 1);
        assert_eq!(messages.last(), Some(&tagged(b'V', &[99])));
    }

    #[test]
    fn a_page_that_connects_late_catches_up() {
        let hub = Hub::new(&About::default());
        hub.publish(Out::Console(b"boot".to_vec()));
        hub.publish(Out::Console(b"ed".to_vec()));
        hub.publish(Out::Picture(vec![b'V', 1]));
        let messages = hub.join(false).take(Duration::ZERO).unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1], tagged(b'C', b"booted"));
    }

    #[test]
    fn a_page_in_use_keeps_another_from_opening() {
        let hub = Hub::new(&About::default());
        let unused = hub.join(true);
        let used = hub.join(false);
        assert!(!hub.make_way());
        assert_eq!(unused.take(Duration::ZERO).unwrap().len(), 1);
        assert_eq!(used.take(Duration::ZERO).unwrap().len(), 1);
    }

    #[test]
    fn unused_pages_give_way_to_the_one_that_opens() {
        let hub = Hub::new(&About::default());
        let early = hub.join(true);
        assert!(hub.make_way());
        let late = hub.join(true);
        let opened = hub.join(false);
        let last = |outbox: &Outbox| outbox.take(Duration::ZERO).unwrap().pop();
        assert_eq!(last(&early), Some(replaced()));
        assert_eq!(last(&late), Some(replaced()));
        assert_ne!(last(&opened), Some(replaced()));
        assert_eq!(hub.lock().clients.len(), 1);
    }
}
