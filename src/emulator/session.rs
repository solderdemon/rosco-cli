//! A running emulator, and the cleanup after it.

use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::EmulatorOptions;
use crate::docker;

pub struct EmulatorSession {
    process: Process,
    console: TcpStream,
    bridge: Option<TcpStream>,
    late_bridge: Option<Listener>,
}

impl EmulatorSession {
    /// Waits for the emulator to connect back.
    pub(super) fn attach(
        mut process: Process,
        listeners: Listeners,
        timeout: Duration,
        options: &EmulatorOptions,
    ) -> Result<Self> {
        if let Some(stderr) = process.child.stderr.take() {
            relay_diagnostics(stderr, options.firmware.is_some());
        }
        let debugger = process.child.stdout.take().map(watch_for_debugger_port);
        let console = listeners.console.accept(&mut process.child, timeout)?;
        // The script starts after the console is there.
        let (bridge, late_bridge) = match listeners.bridge {
            // Not before the debugger lets the machine run.
            Some(bridge) if debugger.is_some() => (None, Some(bridge)),
            Some(bridge) => (Some(bridge.accept(&mut process.child, timeout)?), None),
            None => (None, None),
        };
        if let Some(debugger) = debugger
            && debugger.recv_timeout(timeout).is_err()
        {
            bail!("the emulator did not open a port for the debugger");
        }
        Ok(Self {
            process,
            console,
            bridge,
            late_bridge,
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

    /// In a debugging session, where the script starts with the machine.
    pub fn when_bridged(&mut self, attach: impl FnOnce(TcpStream) + Send + 'static) {
        if let Some(listener) = self.late_bridge.take() {
            std::thread::spawn(move || {
                if let Ok(bridge) = listener.accept_whenever() {
                    attach(bridge);
                }
            });
        }
    }

    pub fn container(&self) -> Option<&str> {
        self.process.container.as_deref()
    }

    /// Whether the emulator ended by itself, and not well.
    pub fn failed(&mut self) -> bool {
        matches!(self.process.child.try_wait(), Ok(Some(status)) if !status.success())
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
                Ok((stream, _)) => return configured(stream),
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

    fn accept_whenever(self) -> Result<TcpStream> {
        self.listener.set_nonblocking(false)?;
        configured(self.listener.accept()?.0)
    }
}

fn configured(stream: TcpStream) -> Result<TcpStream> {
    // macOS and the BSDs pass the listener's non-blocking mode on to the
    // connection.
    stream
        .set_nonblocking(false)
        .and_then(|()| stream.set_nodelay(true))
        .context("could not configure the emulator console connection")?;
    Ok(stream)
}

/// Answers once the port is open. Connecting to find out would not do: the
/// emulator takes only one connection.
fn watch_for_debugger_port(stdout: std::process::ChildStdout) -> mpsc::Receiver<()> {
    let (ready, answer) = mpsc::channel();
    std::thread::spawn(move || {
        let reader = std::io::BufReader::new(stdout);
        for line in std::io::BufRead::lines(reader).map_while(Result::ok) {
            if line.contains("gdbstub: listening") {
                let _ = ready.send(());
            }
        }
    });
    answer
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
