//! The open pages, and what each of them has yet to be sent.

use std::collections::VecDeque;
use std::io::Write;
use std::net::TcpStream;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::json;
use tungstenite::{Bytes, Message};

use super::About;

/// How much of the console a page that connects late is shown.
const BACKLOG: usize = 64 * 1024;
/// Sound beyond this is late, and is dropped.
const MAX_AUDIO: usize = 16;
/// A page this far behind has stopped reading.
const MAX_QUEUE: usize = 4096;

pub enum Out {
    Text(serde_json::Value),
    Console(Vec<u8>),
    Picture(Vec<u8>),
    /// Sound to play, or to draw.
    Samples(u8, Vec<u8>),
}

pub struct Hub {
    inner: Mutex<Inner>,
}

struct Inner {
    clients: Vec<Arc<Outbox>>,
    /// Whether a new page has been opened in place of the unused ones.
    replaced: bool,
    /// What a page that connects late has to be told.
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
    pub fn new(about: &About) -> Self {
        let session = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_millis() as u64);
        let hello = json!({
            "type": "hello",
            "version": super::server::page_version(),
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

    pub fn connect(&self, console: TcpStream, commands: TcpStream) {
        let mut inner = self.lock();
        inner.console = Some(console);
        inner.commands = Some(commands);
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Nothing is left half-changed, so a poisoned lock is still good.
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn publish(&self, out: Out) {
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

    pub fn join(&self, unused: bool) -> Arc<Outbox> {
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

    /// Whether to open a page, because none is in use. Unused ones, also those
    /// still to come, are told that they are replaced.
    pub fn make_way(&self) -> bool {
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

    pub fn leave(&self, outbox: &Arc<Outbox>) {
        self.lock()
            .clients
            .retain(|client| !Arc::ptr_eq(client, outbox));
    }

    pub fn receive(&self, message: &Message) {
        let inner = self.lock();
        match message {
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

/// Turns a message into a line for the bridge: `{"pin": 3, "ground": true}`,
/// `{"key": 28, "down": true}` with a PS/2 scan code, or `{"mouse": [5, -2,
/// 1]}` with the movement and the buttons held.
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

/// A slow page misses pictures and sound, but never the console or the pins.
#[derive(Default)]
pub struct Outbox {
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

    /// Empty if nothing turns up in `wait`; `None` once the page is too far
    /// behind.
    pub fn take(&self, wait: Duration) -> Option<Vec<Message>> {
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

#[cfg(test)]
mod tests {
    use super::*;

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
