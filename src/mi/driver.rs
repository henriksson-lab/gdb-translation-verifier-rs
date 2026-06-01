//! Driver that spawns `gdb -i=mi3`, writes tokenized commands, and returns
//! parsed responses.
//!
//! A background reader thread parses MI lines off the child's stdout into
//! `Record`s and pushes them onto a channel. The foreground `send()` method
//! writes a command and drains records until it sees the result record whose
//! token matches. Unrelated stream/async records that arrive in the meantime
//! are buffered so they can be consumed by `wait_stopped()` or `drain_events()`.

use super::parser::parse_line;
use super::record::{AsyncKind, Record, ResultClass};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ResultRecord {
    pub token: u32,
    pub class: ResultClass,
    pub payload: BTreeMap<String, super::record::Value>,
}

#[derive(Debug, Clone)]
pub struct AsyncRecord {
    pub class: String,
    pub payload: BTreeMap<String, super::record::Value>,
}

pub struct Driver {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    rx: Receiver<Record>,
    pending: VecDeque<Record>,
    next_token: u32,
    reader: Option<JoinHandle<()>>,
    label: String,
}

impl Driver {
    /// Spawn gdb with `-i=mi3 --args <binary> <args...>`.
    ///
    /// `label` is used in error messages and (later) NDJSON event output.
    pub fn spawn(label: impl Into<String>, binary: &Path, args: &[String]) -> Result<Self> {
        let label = label.into();
        let mut cmd = Command::new("gdb");
        cmd.args(["-q", "-nx", "-i=mi3", "--args"])
            .arg(binary)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .with_context(|| format!("spawn gdb for {label}"))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow!("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?;
        let stderr = child.stderr.take();

        let (tx, rx) = mpsc::channel();
        let reader_label = label.clone();
        let reader = thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match r.read_line(&mut line) {
                    Ok(0) => break, // EOF
                    Ok(_) => {}
                    Err(e) => {
                        eprintln!("[{reader_label}] read error: {e}");
                        break;
                    }
                }
                let trimmed = line.trim_end_matches(['\n', '\r']);
                if trimmed.is_empty() {
                    continue;
                }
                match parse_line(trimmed) {
                    Ok(rec) => {
                        if tx.send(rec).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        eprintln!("[{reader_label}] parse error: {e} on line: {trimmed:?}");
                    }
                }
            }
        });

        // Drain stderr in its own thread to avoid blocking gdb.
        if let Some(stderr) = stderr {
            let lbl = label.clone();
            thread::spawn(move || {
                let r = BufReader::new(stderr);
                for line in r.lines().flatten() {
                    eprintln!("[{lbl} stderr] {line}");
                }
            });
        }

        let mut drv = Driver {
            child: Some(child),
            stdin: Some(stdin),
            rx,
            pending: VecDeque::new(),
            next_token: 1,
            reader: Some(reader),
            label,
        };

        // Drain the initial banner / first prompt.
        drv.drain_until_prompt(Duration::from_secs(10))
            .context("waiting for initial gdb prompt")?;
        Ok(drv)
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    fn drain_until_prompt(&mut self, timeout: Duration) -> Result<()> {
        // Check already-buffered records first.
        if let Some(i) = self
            .pending
            .iter()
            .position(|r| matches!(r, Record::Prompt))
        {
            // Drop everything up to and including the prompt.
            self.pending.drain(..=i);
            return Ok(());
        }
        let deadline = Instant::now() + timeout;
        loop {
            let rec = self.recv_next(deadline).with_context(|| {
                format!("timeout/eof waiting for initial prompt [{}]", self.label)
            })?;
            match rec {
                Record::Prompt => return Ok(()),
                other => self.pending.push_back(other),
            }
        }
    }

    /// Send an MI command and wait for its `^<class>` result record.
    /// For exec commands (`-exec-run`, `-exec-step`, ...) the returned class
    /// is typically `Running`, and the caller should then `wait_stopped()`.
    pub fn send(&mut self, cmd: &str) -> Result<ResultRecord> {
        self.send_with_timeout(cmd, Duration::from_secs(30))
    }

    pub fn send_with_timeout(&mut self, cmd: &str, timeout: Duration) -> Result<ResultRecord> {
        let token = self.next_token;
        self.next_token = self.next_token.wrapping_add(1).max(1);
        let full = format!("{token}{cmd}\n");
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("driver stdin closed [{}]", self.label))?;
        stdin
            .write_all(full.as_bytes())
            .with_context(|| format!("writing command [{}]: {cmd}", self.label))?;
        stdin.flush().ok();

        // Scan pending once for an already-arrived match.
        if let Some(i) = self
            .pending
            .iter()
            .position(|r| matches!(r, Record::Result { token: Some(t), .. } if *t == token))
        {
            if let Some(Record::Result { class, payload, .. }) = self.pending.remove(i) {
                return Ok(ResultRecord {
                    token,
                    class,
                    payload,
                });
            }
        }
        let deadline = Instant::now() + timeout;
        loop {
            let rec = self.recv_next(deadline)?;
            match rec {
                Record::Result {
                    token: Some(t),
                    class,
                    payload,
                } if t == token => {
                    return Ok(ResultRecord {
                        token,
                        class,
                        payload,
                    });
                }
                other => self.pending.push_back(other),
            }
        }
    }

    /// Block until the next `*stopped` async exec record arrives.
    pub fn wait_stopped(&mut self, timeout: Duration) -> Result<AsyncRecord> {
        // Scan pending once.
        if let Some(i) = self.pending.iter().position(|r| {
            matches!(
                r,
                Record::Async {
                    kind: AsyncKind::Exec,
                    class,
                    ..
                } if class == "stopped"
            )
        }) {
            if let Some(Record::Async { class, payload, .. }) = self.pending.remove(i) {
                return Ok(AsyncRecord { class, payload });
            }
        }
        let deadline = Instant::now() + timeout;
        loop {
            let rec = self.recv_next(deadline)?;
            match rec {
                Record::Async {
                    kind: AsyncKind::Exec,
                    class,
                    payload,
                    ..
                } if class == "stopped" => {
                    return Ok(AsyncRecord { class, payload });
                }
                other => self.pending.push_back(other),
            }
        }
    }

    /// Block until the next record arrives from the channel.
    /// Does NOT look at `pending` — callers must consult pending first if desired.
    fn recv_next(&mut self, deadline: Instant) -> Result<Record> {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| anyhow!("timeout [{}]", self.label))?;
        match self.rx.recv_timeout(remaining) {
            Ok(r) => Ok(r),
            Err(RecvTimeoutError::Timeout) => bail!("timeout [{}]", self.label),
            Err(RecvTimeoutError::Disconnected) => {
                bail!("gdb reader disconnected [{}]", self.label)
            }
        }
    }

    /// Non-blocking: return any records received so far that haven't been
    /// consumed by `send`/`wait_stopped`.
    #[allow(dead_code)]
    pub fn drain_events(&mut self) -> Vec<Record> {
        let mut out: Vec<_> = self.pending.drain(..).collect();
        while let Ok(r) = self.rx.try_recv() {
            out.push(r);
        }
        out
    }

    /// Send `-gdb-exit` and wait for the child to finish.
    pub fn quit(mut self) -> Result<()> {
        self.shutdown();
        Ok(())
    }

    fn shutdown(&mut self) {
        if let Some(mut stdin) = self.stdin.take() {
            let _ = stdin.write_all(b"999-gdb-exit\n");
            let _ = stdin.flush();
        }
        if let Some(mut child) = self.child.take() {
            // Give gdb a moment to exit cleanly.
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() >= deadline => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    Ok(None) => thread::sleep(Duration::from_millis(20)),
                    Err(_) => {
                        let _ = child.kill();
                        break;
                    }
                }
            }
        }
        if let Some(h) = self.reader.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.shutdown();
    }
}
