//! Typed, higher-level operations layered on top of `mi::Driver`.
//!
//! Parses MI payloads into `Frame`/`Arg`/`StopEvent` structs and adds
//! convenience methods for the debug loop used by the comparator.

use crate::mi::driver::{AsyncRecord, Driver, ResultRecord};
use crate::mi::record::{ResultClass, Value};
use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use std::time::Duration;

#[derive(Debug, Clone, Serialize)]
pub struct Frame {
    pub level: Option<u32>,
    pub func: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub addr: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<Arg>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Arg {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StopEvent {
    pub reason: String,
    pub frame: Option<Frame>,
    pub bkptno: Option<String>,
    /// Populated by `-exec-finish`: `gdb-result-var` (e.g. "$1") and
    /// `return-value` (e.g. "10").
    pub return_value: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BreakpointId(pub String);

impl Frame {
    fn from_tuple(t: &std::collections::BTreeMap<String, Value>) -> Result<Self> {
        let func = t
            .get("func")
            .and_then(|v| v.as_str())
            .unwrap_or("??")
            .to_string();
        let file = t.get("file").and_then(|v| v.as_str()).map(String::from);
        let fullname = t.get("fullname").and_then(|v| v.as_str()).map(String::from);
        let line = t
            .get("line")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok());
        let addr = t.get("addr").and_then(|v| v.as_str()).map(String::from);
        let level = t
            .get("level")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok());
        let args = if let Some(Value::ValueList(items)) = t.get("args") {
            items
                .iter()
                .filter_map(|v| {
                    if let Value::Tuple(a) = v {
                        Some(Arg {
                            name: a.get("name").and_then(|x| x.as_str())?.to_string(),
                            value: a.get("value").and_then(|x| x.as_str()).map(String::from),
                        })
                    } else {
                        None
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        Ok(Frame {
            level,
            func,
            file: fullname.or(file),
            line,
            addr,
            args,
        })
    }
}

/// Stepping / inspection primitives layered on top of `Driver`.
impl Driver {
    pub fn configure_for_comparison(&mut self) -> Result<()> {
        self.send("-gdb-set mi-async on")?;
        // Quiet inferior output so it doesn't interleave with MI.
        self.send("-gdb-set inferior-tty /dev/null")?;
        // Stop on any signal / exit info.
        self.send("-gdb-set print elements 0")?;
        self.send("-gdb-set pagination off")?;
        Ok(())
    }

    pub fn set_breakpoint(&mut self, location: &str) -> Result<BreakpointId> {
        self.set_breakpoint_with_condition(location, None)
    }

    pub fn set_breakpoint_with_condition(
        &mut self,
        location: &str,
        condition: Option<&str>,
    ) -> Result<BreakpointId> {
        let cmd = format!("-break-insert {location}");
        let r = self.send(&cmd)?;
        require_done(&r, "break-insert")?;
        let bkpt = r
            .payload
            .get("bkpt")
            .ok_or_else(|| anyhow!("no bkpt in result"))?;
        if let Value::Tuple(t) = bkpt {
            let n = t
                .get("number")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("breakpoint has no number"))?
                .to_string();
            if let Some(cond) = condition {
                let cmd = format!("-break-condition {n} {}", mi_quote(cond));
                let r = self.send(&cmd)?;
                require_done(&r, "break-condition")?;
            }
            Ok(BreakpointId(n))
        } else {
            bail!("bkpt was not a tuple");
        }
    }

    pub fn evaluate_expression(&mut self, expr: &str) -> Result<Option<String>> {
        let cmd = format!("-data-evaluate-expression {}", mi_quote(expr));
        let r = self.send(&cmd)?;
        require_done(&r, "data-evaluate-expression")?;
        Ok(r.payload
            .get("value")
            .and_then(|v| v.as_str())
            .map(String::from))
    }

    /// Run to the first stop.
    pub fn run(&mut self, timeout: Duration) -> Result<StopEvent> {
        let r = self.send("-exec-run")?;
        require_running(&r, "exec-run")?;
        let s = self.wait_stopped(timeout)?;
        Ok(parse_stop(s))
    }

    pub fn cont(&mut self, timeout: Duration) -> Result<StopEvent> {
        let r = self.send("-exec-continue")?;
        require_running(&r, "exec-continue")?;
        let s = self.wait_stopped(timeout)?;
        Ok(parse_stop(s))
    }

    pub fn step_into(&mut self, timeout: Duration) -> Result<StopEvent> {
        let r = self.send("-exec-step")?;
        require_running(&r, "exec-step")?;
        let s = self.wait_stopped(timeout)?;
        Ok(parse_stop(s))
    }

    pub fn step_over(&mut self, timeout: Duration) -> Result<StopEvent> {
        let r = self.send("-exec-next")?;
        require_running(&r, "exec-next")?;
        let s = self.wait_stopped(timeout)?;
        Ok(parse_stop(s))
    }

    pub fn finish(&mut self, timeout: Duration) -> Result<StopEvent> {
        let r = self.send("-exec-finish")?;
        require_running(&r, "exec-finish")?;
        let s = self.wait_stopped(timeout)?;
        Ok(parse_stop(s))
    }

    /// Full backtrace, frame 0 first.
    pub fn backtrace(&mut self) -> Result<Vec<Frame>> {
        let r = self.send("-stack-list-frames")?;
        require_done(&r, "stack-list-frames")?;
        let stack = r
            .payload
            .get("stack")
            .ok_or_else(|| anyhow!("no stack in result"))?;
        let frames = if let Value::ResultList(items) = stack {
            items
                .iter()
                .filter_map(|(k, v)| {
                    if k == "frame" {
                        if let Value::Tuple(t) = v {
                            Frame::from_tuple(t).ok()
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                })
                .collect()
        } else if let Value::ValueList(items) = stack {
            items
                .iter()
                .filter_map(|v| {
                    if let Value::Tuple(t) = v {
                        Frame::from_tuple(t).ok()
                    } else {
                        None
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        Ok(frames)
    }

    /// Fetch args (with values) for every frame. Returns one Vec per frame.
    pub fn all_frame_args(&mut self) -> Result<Vec<Vec<Arg>>> {
        // 1 = include values; no from/to → all frames.
        let r = self.send("-stack-list-arguments 1")?;
        require_done(&r, "stack-list-arguments")?;
        let sa = r
            .payload
            .get("stack-args")
            .ok_or_else(|| anyhow!("no stack-args in result"))?;
        let mut out = Vec::new();
        let frame_iter: Box<dyn Iterator<Item = &Value>> = match sa {
            Value::ResultList(items) => Box::new(
                items
                    .iter()
                    .filter_map(|(k, v)| (k == "frame").then_some(v)),
            ),
            Value::ValueList(items) => Box::new(items.iter()),
            _ => bail!("stack-args shape unexpected"),
        };
        for v in frame_iter {
            if let Value::Tuple(t) = v {
                let args = if let Some(Value::ValueList(items)) = t.get("args") {
                    items
                        .iter()
                        .filter_map(|x| {
                            if let Value::Tuple(a) = x {
                                Some(Arg {
                                    name: a.get("name").and_then(|x| x.as_str())?.to_string(),
                                    value: a
                                        .get("value")
                                        .and_then(|x| x.as_str())
                                        .map(String::from),
                                })
                            } else {
                                None
                            }
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                out.push(args);
            }
        }
        Ok(out)
    }

    pub fn skip_function(&mut self, name: &str) -> Result<()> {
        let cmd = format!("-interpreter-exec console \"skip function {name}\"");
        let _ = self.send(&cmd)?;
        Ok(())
    }

    pub fn skip_file(&mut self, file: &str) -> Result<()> {
        let cmd = format!("-interpreter-exec console \"skip file {file}\"");
        let _ = self.send(&cmd)?;
        Ok(())
    }

    /// Enrich a StopEvent's `frame` with arguments-with-values for frame 0.
    /// (The `*stopped` payload includes frame info but often only arg names.)
    pub fn enrich_stop_frame(&mut self, stop: &mut StopEvent) -> Result<()> {
        let args = self.send("-stack-list-arguments 1 0 0")?;
        require_done(&args, "stack-list-arguments")?;
        let sa = args
            .payload
            .get("stack-args")
            .ok_or_else(|| anyhow!("no stack-args"))?;
        let first = match sa {
            Value::ResultList(items) => items.iter().find(|(k, _)| k == "frame").map(|(_, v)| v),
            Value::ValueList(items) => items.first(),
            _ => None,
        };
        if let Some(Value::Tuple(t)) = first {
            if let Some(Value::ValueList(items)) = t.get("args") {
                let a: Vec<Arg> = items
                    .iter()
                    .filter_map(|v| {
                        if let Value::Tuple(a) = v {
                            Some(Arg {
                                name: a.get("name").and_then(|x| x.as_str())?.to_string(),
                                value: a.get("value").and_then(|x| x.as_str()).map(String::from),
                            })
                        } else {
                            None
                        }
                    })
                    .collect();
                if let Some(f) = stop.frame.as_mut() {
                    f.args = a;
                }
            }
        }
        Ok(())
    }
}

fn parse_stop(a: AsyncRecord) -> StopEvent {
    let reason = a
        .payload
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let bkptno = a
        .payload
        .get("bkptno")
        .and_then(|v| v.as_str())
        .map(String::from);
    let frame = if let Some(Value::Tuple(t)) = a.payload.get("frame") {
        Frame::from_tuple(t).ok()
    } else {
        None
    };
    let return_value = a
        .payload
        .get("return-value")
        .and_then(|v| v.as_str())
        .map(String::from);
    StopEvent {
        reason,
        frame,
        bkptno,
        return_value,
    }
}

fn mi_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn require_done(r: &ResultRecord, what: &str) -> Result<()> {
    if r.class == ResultClass::Done {
        Ok(())
    } else {
        let msg = r.payload.get("msg").and_then(|v| v.as_str()).unwrap_or("?");
        Err(anyhow!("{what} failed ({:?}): {msg}", r.class))
    }
    .with_context(|| format!("expected ^done for {what}"))
}

fn require_running(r: &ResultRecord, what: &str) -> Result<()> {
    if matches!(r.class, ResultClass::Running | ResultClass::Done) {
        Ok(())
    } else {
        let msg = r.payload.get("msg").and_then(|v| v.as_str()).unwrap_or("?");
        Err(anyhow!("{what} failed ({:?}): {msg}", r.class))
    }
}
