//! The daemon of another machine, over SSH. A pipe called `ssh:<host>` is
//! `ssh <host> beacon --bridge`: the Beacon there puts its own daemon's
//! pipe on its standard input and output, and the two ends speak as they
//! do on one machine. Who may connect, and how, is SSH's to know: its
//! configuration, its keys, its agent.

use crate::client::{Launch, Line};
use crate::protocol::{read_frame, write_frame};
use crate::os;
use std::io;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};

/// What a pipe on another machine begins with.
const PREFIX: &str = "ssh:";
/// The line the bridge begins with, and after it the shell of that
/// machine. What a login there prints of its own may come before it.
const HERE: &str = "\u{1}beacon-bridge ";
/// And when it cannot do it, with why.
const NOT_HERE: &str = "\u{1}beacon-bridge-failed ";
/// How much of that is looked through for the line.
const NOISE: u64 = 1 << 20;
/// How long the other machine has to say it.
const PATIENCE: Duration = Duration::from_secs(40);
/// How often a window lets the bridge know that it is still there, in a
/// message that is for the bridge alone, and how long the bridge waits
/// for one. A connection that broke without a word would otherwise hold
/// its session, and the window coming back could not have it.
pub(crate) const BEAT_EVERY: Duration = Duration::from_secs(10);
pub(crate) const BEAT: u8 = 255;
const SILENCE: Duration = Duration::from_secs(60);
/// What is run on the other machine. Where Beacon's own installer puts it
/// may not be on the path of a command there, so that is tried after. Two
/// commands and not one with an `||`, which not every shell knows.
const COMMANDS: [&str; 2] = ["beacon --bridge", "~/.local/bin/beacon --bridge"];
/// A program to run in place of `ssh`, with the same arguments.
const PROGRAM_ENV: &str = "BEACON_SSH";

/// The machine a pipe is on, if that is another one.
pub fn machine_of(pipe: &str) -> Option<&str> {
    pipe.strip_prefix(PREFIX)
}

/// The pipe of `machine`'s daemon: a host as `ssh` is given it. None for
/// what cannot be one, or what `ssh` would take for an option.
pub fn pipe_on(machine: &str) -> Option<String> {
    let machine = machine.trim();
    let odd = |c: char| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '`' | '$' | ';' | '|' | '&' | '<' | '>' | '(' | ')');
    (!machine.is_empty() && !machine.starts_with('-') && !machine.contains(odd)).then(|| format!("{PREFIX}{machine}"))
}

/// A connection to the daemon of another machine.
pub(crate) struct Ssh {
    pub stream: Box<dyn Line>,
    /// It ends by itself when the stream is let go of.
    pub child: Child,
    /// The command line of that machine's shell.
    pub shell: String,
}

/// Connect to the daemon on `machine`, which is started there if none runs.
pub(crate) async fn connect(machine: &str) -> io::Result<Ssh> {
    if pipe_on(machine).is_none() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{machine:?} is not the name of a machine")));
    }
    for command in COMMANDS {
        if let Some(ssh) = connect_with(machine, command).await? {
            return Ok(ssh);
        }
    }
    Err(io::Error::new(io::ErrorKind::Unsupported, format!("Beacon is not on the path of {machine}, or is of a version from before it could do this")))
}

/// As [`connect`], with `command` run there. None if there is no such command.
async fn connect_with(machine: &str, command: &str) -> io::Result<Option<Ssh>> {
    let program = std::env::var_os(PROGRAM_ENV).filter(|p| !p.is_empty()).unwrap_or_else(|| "ssh".into());
    let mut ssh = Command::new(&program);
    // There is nobody to type a password at, and a connection that is no
    // more is to be noticed.
    ssh.args(["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=15", "-o", "ServerAliveInterval=10", "-o", "ServerAliveCountMax=3", "--"]);
    ssh.arg(machine).arg(command);
    ssh.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    ssh.creation_flags(0x0800_0000); // no console window of its own
    let mut child = ssh.spawn().map_err(|e| io::Error::new(e.kind(), format!("{} did not start: {e}", program.to_string_lossy())))?;
    let gone = || io::Error::other("no way to talk to ssh");
    let (write, read, said) = (child.stdin.take().ok_or_else(gone)?, child.stdout.take().ok_or_else(gone)?, child.stderr.take().ok_or_else(gone)?);
    // The last it complains of, for who is to be told.
    let complaint = Arc::new(Mutex::new(String::new()));
    let heard = complaint.clone();
    let listening = tokio::spawn(async move {
        let mut lines = BufReader::new(said).split(b'\n');
        while let Ok(Some(line)) = lines.next_segment().await {
            let line = String::from_utf8_lossy(&line).trim().to_string();
            if !line.is_empty()
                && let Ok(mut last) = heard.lock()
            {
                *last = line;
            }
        }
    });
    let mut read = BufReader::new(read);
    let shell = tokio::time::timeout(PATIENCE, async {
        let mut left = (&mut read).take(NOISE);
        let mut line = Vec::new();
        loop {
            line.clear();
            if left.read_until(b'\n', &mut line).await? == 0 {
                return io::Result::Ok(None);
            }
            let line = String::from_utf8_lossy(&line);
            if let Some((_, why)) = line.split_once(NOT_HERE) {
                return Err(io::Error::other(why.trim()));
            }
            if let Some((_, shell)) = line.split_once(HERE) {
                return Ok(Some(shell.trim().to_string()));
            }
        }
    });
    let ended = match shell.await {
        Ok(Ok(Some(shell))) => return Ok(Some(Ssh { stream: Box::new(tokio::io::join(read, write)), child, shell })),
        Ok(Err(e)) => return Err(io::Error::new(e.kind(), format!("{machine}: {e}"))),
        Ok(Ok(None)) => true,
        Err(_) => false,
    };
    if !ended {
        return Err(io::Error::new(io::ErrorKind::TimedOut, format!("Beacon on {machine} did not answer; it may be of a version from before it could")));
    }
    drop(write);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    let _ = tokio::time::timeout(Duration::from_secs(1), listening).await;
    // (What ssh itself fails with is 255; anything else is the shell's
    // word there, which knows no such command.)
    if matches!(status, Ok(Ok(status)) if !matches!(status.code(), Some(0 | 255) | None)) {
        return Ok(None);
    }
    let why = complaint.lock().map(|last| last.clone()).unwrap_or_default();
    Err(io::Error::new(io::ErrorKind::ConnectionRefused, if why.is_empty() { format!("the connection to {machine} ended at once") } else { why }))
}

/// Be the other end of that: put the daemon on `pipe`, started with
/// `launch` if it does not run, on this process's standard input and
/// output, until either ends. `shell` is what a pane runs here when
/// nothing else is asked for.
pub fn bridge(pipe: &str, launch: &Launch, shell: &str) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let mut output = tokio::io::stdout();
        let stream = match crate::client::open_here(pipe, Some(launch)).await {
            Ok((stream, _)) => stream,
            Err(e) => {
                output.write_all(format!("{NOT_HERE}{}\n", e.to_string().replace(['\r', '\n'], " ")).as_bytes()).await?;
                return output.flush().await;
            }
        };
        let (mut from, mut to) = tokio::io::split(stream);
        output.write_all(format!("{HERE}{}\n", shell.replace(['\r', '\n'], " ")).as_bytes()).await?;
        output.flush().await?;
        let window = async {
            let mut input = BufReader::new(tokio::io::stdin());
            while let Ok(Ok((kind, payload))) = tokio::time::timeout(SILENCE, read_frame(&mut input)).await {
                if kind != BEAT && write_frame(&mut to, (kind, payload)).await.is_err() {
                    break;
                }
            }
            // Its last words are on their way; the daemon reads them.
            let _ = to.shutdown().await;
        };
        tokio::select! {
            _ = window => {}
            _ = tokio::io::copy(&mut from, &mut output) => { let _ = output.flush().await; }
        }
        Ok(())
    })?;
    // A read of the input may still be waited for, which nothing ends.
    runtime.shutdown_background();
    Ok(())
}

/// Whether a daemon listens on `pipe`. One on another machine is taken to:
/// it is started there when it is asked for.
pub fn listening(pipe: &str) -> bool {
    machine_of(pipe).is_some() || os::listening(pipe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_is_a_host_and_nothing_more() {
        for (name, pipe) in [("box", "ssh:box"), (" me@box ", "ssh:me@box"), ("ssh://me@box:2222", "ssh:ssh://me@box:2222"), ("fe80::1%eth0", "ssh:fe80::1%eth0")] {
            assert_eq!(pipe_on(name).as_deref(), Some(pipe));
            assert_eq!(machine_of(pipe), Some(name.trim()));
        }
        for bad in ["", " ", "-oProxyCommand=x", "a b", "a;b", "$(x)", "a\nb"] {
            assert_eq!(pipe_on(bad), None, "{bad:?}");
        }
        assert_eq!(machine_of("/run/user/1000/beacon-mux-v12.sock"), None);
        assert_eq!(machine_of(r"\\.\pipe\beacon-mux-v12-me"), None);
    }
}
