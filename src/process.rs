//! Running programs without showing their output.

use std::io;
use std::process::{Command, ExitStatus, Stdio};

pub fn run_silently(command: &mut Command) -> io::Result<ExitStatus> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
}

pub fn succeeds(command: &mut Command) -> bool {
    run_silently(command).is_ok_and(|status| status.success())
}
