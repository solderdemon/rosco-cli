//! The panel: a page in the browser showing what the expansion cards do.
//!
//! A script in the emulator (`panel/bridge.lua`) sends the picture, the sound
//! and the pins here over a socket, and they go on to the page over a
//! WebSocket. Clicks travel the same way back.

mod hub;
mod picture;
mod server;

use std::io::Read;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::json;

use crate::process;
use hub::{Hub, Out};

/// Tried first, so a page left open from the last run finds this one.
pub const DEFAULT_PORT: u16 = 6800;

/// How long an open page gets to find the new run before another opens.
const REJOIN_GRACE: Duration = Duration::from_secs(1);

/// A picture is a few megabytes.
const MAX_MESSAGE: usize = 32 * 1024 * 1024;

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
    /// Without `port`, any free one will do if the usual one is taken.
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
                    let _ = server::answer(stream, port, &hub);
                });
            }
        });
        Ok(Self { hub, port })
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }

    /// Attaches later, from another thread.
    pub fn connector(&self) -> Connector {
        Connector(self.hub.clone())
    }

    pub fn attach(&self, console: TcpStream, bridge: TcpStream) -> Result<()> {
        self.connector().attach(console, bridge)
    }

    /// Shows the page what the terminal shows.
    pub fn tee(&self, console: TcpStream) -> Tee {
        Tee {
            console,
            hub: self.hub.clone(),
        }
    }

    /// Opens the page, unless one from an earlier run is in use.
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

pub struct Connector(Arc<Hub>);

impl Connector {
    pub fn attach(self, console: TcpStream, bridge: TcpStream) -> Result<()> {
        let commands = bridge
            .try_clone()
            .context("could not clone the panel's connection to the emulator")?;
        self.0.connect(console, commands);
        let hub = self.0;
        std::thread::spawn(move || {
            let _ = relay(bridge, &hub);
        });
        Ok(())
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.hub.publish(Out::Text(json!({"type": "ended"})));
        // Lets the message out before the process exits.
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
    // The address is printed anyway, so a failure needs no message.
    let _ = process::run_silently(command.arg(url));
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
                if let Some(picture) = picture::encode(&payload) {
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
