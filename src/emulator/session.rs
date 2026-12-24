//! A running emulator, and the cleanup after it.

use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::docker;

pub struct EmulatorSession {
    /// Held for its `Drop`.
    _process: Process,
    console: TcpStream,
    bridge: Option<TcpStream>,
}

impl EmulatorSession {
    /// Waits for the emulator to connect back.
    pub(super) fn attach(
        mut process: Process,
        listeners: &Listeners,
        timeout: Duration,
        own_firmware: bool,
    ) -> Result<Self> {
        if let Some(stderr) = process.child.stderr.take() {
            relay_diagnostics(stderr, own_firmware);
        }
        let console = listeners.console.accept(&mut process.child, timeout)?;
        // The script starts after the console is there.
        let bridge = match &listeners.bridge {
            Some(bridge) => Some(bridge.accept(&mut process.child, timeout)?),
            None => None,
        };
        Ok(Self {
            _process: process,
            console,
            bridge,
        })
    }

    pub fn console(&self) -> Result<TcpStream> {
        self.console
            .try_clone()
            .context("could not clone the emulator console connection")
    }

    /// There is one reader for it, so it can be taken once.
    pub fn take_bridge(&mut self) -> Option<TcpStream> {
        self.bridge.take()
    }
}

pub(super) struct Process {
    pub child: Child,
    pub container: Option<String>,
    /// Removed after `drop` has stopped the emulator.
    pub _scratch: Option<Scratch>,
}

impl Drop for Process {
    fn drop(&mut self) {
        // Killing `docker run` alone would leave the container behind.
        if let Some(container) = &self.container {
            docker::remove_container(container);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A directory that is removed with the session.
pub(super) struct Scratch(PathBuf);

impl Scratch {
    /// `port` makes the name unique.
    pub fn create(port: u16) -> Result<Self> {
        let path = std::env::temp_dir().join(format!("rosco-cli-{}-{port}", std::process::id()));
        std::fs::create_dir_all(&path)
            .with_context(|| format!("could not create {}", path.display()))?;
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) struct Listeners {
    pub console: Listener,
    pub bridge: Option<Listener>,
}

impl Listeners {
    pub fn open(address: Ipv4Addr, with_bridge: bool) -> Result<Self> {
        Ok(Self {
            console: Listener::open(address)?,
            bridge: with_bridge.then(|| Listener::open(address)).transpose()?,
        })
    }
}

/// MAME tries to connect before it listens, so we listen first. That way no
/// boot output is lost.
pub(super) struct Listener {
    listener: TcpListener,
    pub port: u16,
}

impl Listener {
    fn open(address: Ipv4Addr) -> Result<Self> {
        let listener = TcpListener::bind(SocketAddrV4::new(address, 0))
            .context("could not open a local port for the emulator console")?;
        let port = listener
            .local_addr()
            .context("could not determine the emulator console port")?
            .port();
        listener
            .set_nonblocking(true)
            .context("could not configure the emulator console listener")?;
        Ok(Self { listener, port })
    }

    fn accept(&self, child: &mut Child, timeout: Duration) -> Result<TcpStream> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    // macOS and the BSDs pass the listener's non-blocking mode
                    // on to the connection.
                    stream
                        .set_nonblocking(false)
                        .and_then(|()| stream.set_nodelay(true))
                        .context("could not configure the emulator console connection")?;
                    return Ok(stream);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => return Err(error).context("emulator console connection failed"),
            }

            if let Some(status) = child
                .try_wait()
                .context("could not check on the emulator process")?
            {
                bail!("the emulator exited before connecting its console ({status})");
            }

            if Instant::now() >= deadline {
                bail!(
                    "the emulator did not connect its console within {} seconds",
                    timeout.as_secs()
                );
            }

            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn relay_diagnostics(stderr: std::process::ChildStderr, own_firmware: bool) {
    std::thread::spawn(move || {
        let reader = std::io::BufReader::new(stderr);
        for line in std::io::BufRead::lines(reader).map_while(Result::ok) {
            if !expected(&line, own_firmware) {
                eprintln!("{line}");
            }
        }
    });
}

/// Whether a line is noise: MAME warns about `-video none`, and about a
/// firmware that is not its own, which is the point of a firmware project.
fn expected(line: &str, own_firmware: bool) -> bool {
    const VIDEO: &str = "-video none doesn't make much sense";
    const SUBSTITUTED: &[&str] = &[
        "WRONG LENGTH",
        "WRONG CHECKSUMS",
        "EXPECTED: CRC",
        "FOUND: CRC",
        "WARNING: the machine might not run correctly.",
    ];

    if line.contains(VIDEO) {
        return true;
    }
    own_firmware && SUBSTITUTED.iter().any(|noise| line.contains(noise))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_emulator_noticing_a_substituted_firmware_is_not_news() {
        let complaint = "rosco_m68k.rom WRONG LENGTH (expected: 000da000 found: 000000e6)";
        assert!(expected(complaint, true));
        // In a project that did not replace the firmware, the same line means
        // the emulator's own ROM set is broken, and that is worth saying.
        assert!(!expected(complaint, false));
    }
}
