//! Comparison logic: drive two debug sessions in parallel, detect the first
//! divergence, emit structured events.

use crate::mi::driver::Driver;
use crate::session::{Arg, Frame, StopEvent};
use anyhow::Result;
use regex::Regex;
use serde::Serialize;
use std::time::Duration;

/// Entry points for trace mode — where both sides should stop before tracing begins.
#[derive(Debug, Clone)]
pub struct TraceEntry {
    pub c_loc: String,
    pub rust_loc: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event")]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Started {
        c_label: String,
        rust_label: String,
    },
    SyncOk {
        kind: SyncKind,
        c_func: String,
        rust_func: String,
        args_matched: bool,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        arg_diffs: Vec<ArgDiff>,
    },
    StepOk {
        c_func: String,
        rust_func: String,
    },
    FinishOk {
        c_func: String,
        rust_func: String,
        return_value: String,
    },
    Divergence {
        reason: DivergenceReason,
        c_frame: Option<Frame>,
        rust_frame: Option<Frame>,
        c_backtrace: Vec<Frame>,
        rust_backtrace: Vec<Frame>,
        last_matched: Vec<(String, String)>,
    },
    Done {
        status: DoneStatus,
        stops: u32,
    },
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SyncKind {
    Entry,
    Finish,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DivergenceReason {
    FuncMismatch {
        c: String,
        rust: String,
    },
    ArgMismatch {
        func: String,
        diffs: Vec<ArgDiff>,
    },
    ReturnValueMismatch {
        func: String,
        c: String,
        rust: String,
    },
    OneExitedEarly {
        which: Side,
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    C,
    Rust,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DoneStatus {
    Equivalent,
    Divergence,
    Timeout,
    MaxSteps,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ArgDiff {
    pub name_c: String,
    pub name_rust: String,
    pub value_c: Option<String>,
    pub value_rust: Option<String>,
}

/// One sync point: a paired (c_location, rust_location) breakpoint.
/// When both sides hit their breakpoint, arguments are compared. If
/// `compare_return` is true, both are then `finish`ed and return values
/// compared.
#[derive(Debug, Clone)]
pub struct SyncPoint {
    pub c_loc: String,
    pub rust_loc: String,
    pub compare_return: bool,
    /// If set, only compare arg values for args whose names match these pairs.
    /// Otherwise: positional comparison.
    pub arg_map: Vec<(String, String)>,
}

/// Transform rules to normalize function names across languages.
#[derive(Debug, Clone, Default)]
pub struct NameMap {
    pub pairs: Vec<(Regex, Regex)>,
}

impl NameMap {
    pub fn equivalent(&self, c_name: &str, rust_name: &str) -> bool {
        if c_name == rust_name {
            return true;
        }
        self.pairs
            .iter()
            .any(|(c, r)| c.is_match(c_name) && r.is_match(rust_name))
    }
}

pub struct CompareOptions {
    pub sync_points: Vec<SyncPoint>,
    pub name_map: NameMap,
    pub timeout: Duration,
    pub max_steps: u32,
    /// Enable free step-into mode after the last sync point.
    pub trace_mode: bool,
    /// Tolerate up to N out-of-order function calls when in trace mode.
    pub reorder_window: usize,
    /// GDB `skip function <name>` patterns, applied once at startup.
    pub skip_c_funcs: Vec<String>,
    pub skip_rust_funcs: Vec<String>,
    /// GDB `skip file <glob>` patterns (e.g. `/usr/include/*`, `*/rustlib/*`).
    pub skip_c_files: Vec<String>,
    pub skip_rust_files: Vec<String>,
    /// Entry breakpoint pair for trace mode (required if trace_mode=true and
    /// sync_points is empty).
    pub trace_entry: Option<TraceEntry>,
}

impl Default for CompareOptions {
    fn default() -> Self {
        CompareOptions {
            sync_points: Vec::new(),
            name_map: NameMap::default(),
            timeout: Duration::from_secs(30),
            max_steps: 10_000,
            trace_mode: false,
            reorder_window: 0,
            skip_c_funcs: Vec::new(),
            skip_rust_funcs: Vec::new(),
            skip_c_files: Vec::new(),
            skip_rust_files: Vec::new(),
            trace_entry: None,
        }
    }
}

pub type EventSink = Box<dyn FnMut(&Event)>;

pub struct Comparator {
    c: Driver,
    rust: Driver,
    opts: CompareOptions,
    last_matched: Vec<(String, String)>,
    stops: u32,
}

impl Comparator {
    pub fn new(c: Driver, rust: Driver, opts: CompareOptions) -> Self {
        Comparator {
            c,
            rust,
            opts,
            last_matched: Vec::new(),
            stops: 0,
        }
    }

    pub fn run(&mut self, sink: EventSink) -> Result<DoneStatus> {
        if self.opts.trace_mode && self.opts.sync_points.is_empty() {
            return self.run_trace(sink);
        }
        self.run_sync(sink)
    }

    fn run_sync(&mut self, mut sink: EventSink) -> Result<DoneStatus> {
        sink(&Event::Started {
            c_label: self.c.label().to_string(),
            rust_label: self.rust.label().to_string(),
        });

        self.c.configure_for_comparison()?;
        self.rust.configure_for_comparison()?;

        // Install skip rules.
        for pat in &self.opts.skip_c_funcs {
            self.c.skip_function(pat).ok();
        }
        for pat in &self.opts.skip_rust_funcs {
            self.rust.skip_function(pat).ok();
        }
        for pat in &self.opts.skip_c_files {
            self.c.skip_file(pat).ok();
        }
        for pat in &self.opts.skip_rust_files {
            self.rust.skip_file(pat).ok();
        }

        // Install all sync-point breakpoints on both sides.
        for sp in &self.opts.sync_points {
            self.c.set_breakpoint(&sp.c_loc)?;
            self.rust.set_breakpoint(&sp.rust_loc)?;
        }

        // Start both inferiors.
        let c_start = self.c.run(self.opts.timeout)?;
        let r_start = self.rust.run(self.opts.timeout)?;
        self.stops += 1;

        let mut c_stop = c_start;
        let mut r_stop = r_start;

        loop {
            if self.stops > self.opts.max_steps {
                sink(&Event::Done {
                    status: DoneStatus::MaxSteps,
                    stops: self.stops,
                });
                return Ok(DoneStatus::MaxSteps);
            }

            // Check for early exit on either side.
            if let Some(status) = exit_status(&c_stop, &r_stop) {
                if status != DoneStatus::Equivalent {
                    let (c_bt, r_bt) = self.both_backtraces();
                    sink(&Event::Divergence {
                        reason: DivergenceReason::OneExitedEarly {
                            which: if is_exit(&c_stop) { Side::C } else { Side::Rust },
                            reason: if is_exit(&c_stop) {
                                c_stop.reason.clone()
                            } else {
                                r_stop.reason.clone()
                            },
                        },
                        c_frame: c_stop.frame.clone(),
                        rust_frame: r_stop.frame.clone(),
                        c_backtrace: c_bt,
                        rust_backtrace: r_bt,
                        last_matched: self.last_matched.clone(),
                    });
                    sink(&Event::Done {
                        status: DoneStatus::Divergence,
                        stops: self.stops,
                    });
                    return Ok(DoneStatus::Divergence);
                }
                sink(&Event::Done {
                    status: DoneStatus::Equivalent,
                    stops: self.stops,
                });
                return Ok(DoneStatus::Equivalent);
            }

            // Compare current frames.
            let c_func = c_stop.frame.as_ref().map(|f| f.func.clone()).unwrap_or_default();
            let r_func = r_stop.frame.as_ref().map(|f| f.func.clone()).unwrap_or_default();

            if !self.opts.name_map.equivalent(&c_func, &r_func) {
                let (c_bt, r_bt) = self.both_backtraces();
                sink(&Event::Divergence {
                    reason: DivergenceReason::FuncMismatch {
                        c: c_func.clone(),
                        rust: r_func.clone(),
                    },
                    c_frame: c_stop.frame.clone(),
                    rust_frame: r_stop.frame.clone(),
                    c_backtrace: c_bt,
                    rust_backtrace: r_bt,
                    last_matched: self.last_matched.clone(),
                });
                sink(&Event::Done {
                    status: DoneStatus::Divergence,
                    stops: self.stops,
                });
                return Ok(DoneStatus::Divergence);
            }

            // Find which sync point this corresponds to (by the C function name).
            let sp = self.find_sync_point(&c_func).cloned();

            // Enrich frames with arg values.
            self.c.enrich_stop_frame(&mut c_stop).ok();
            self.rust.enrich_stop_frame(&mut r_stop).ok();

            let (args_matched, diffs) = compare_args(
                c_stop.frame.as_ref().map(|f| &f.args).unwrap_or(&vec![]),
                r_stop.frame.as_ref().map(|f| &f.args).unwrap_or(&vec![]),
                sp.as_ref().map(|s| &s.arg_map),
            );

            sink(&Event::SyncOk {
                kind: SyncKind::Entry,
                c_func: c_func.clone(),
                rust_func: r_func.clone(),
                args_matched,
                arg_diffs: diffs.clone(),
            });

            if !args_matched {
                let (c_bt, r_bt) = self.both_backtraces();
                sink(&Event::Divergence {
                    reason: DivergenceReason::ArgMismatch {
                        func: c_func.clone(),
                        diffs,
                    },
                    c_frame: c_stop.frame.clone(),
                    rust_frame: r_stop.frame.clone(),
                    c_backtrace: c_bt,
                    rust_backtrace: r_bt,
                    last_matched: self.last_matched.clone(),
                });
                sink(&Event::Done {
                    status: DoneStatus::Divergence,
                    stops: self.stops,
                });
                return Ok(DoneStatus::Divergence);
            }

            self.last_matched.push((c_func.clone(), r_func.clone()));

            // If this sync point asks for return-value comparison, finish both.
            if let Some(sp) = &sp {
                if sp.compare_return {
                    let c_fin = self.c.finish(self.opts.timeout)?;
                    let r_fin = self.rust.finish(self.opts.timeout)?;
                    self.stops += 1;
                    let c_rv = c_fin.return_value.clone().unwrap_or_default();
                    let r_rv = r_fin.return_value.clone().unwrap_or_default();
                    if c_rv != r_rv {
                        let (c_bt, r_bt) = self.both_backtraces();
                        sink(&Event::Divergence {
                            reason: DivergenceReason::ReturnValueMismatch {
                                func: c_func.clone(),
                                c: c_rv,
                                rust: r_rv,
                            },
                            c_frame: c_fin.frame.clone(),
                            rust_frame: r_fin.frame.clone(),
                            c_backtrace: c_bt,
                            rust_backtrace: r_bt,
                            last_matched: self.last_matched.clone(),
                        });
                        sink(&Event::Done {
                            status: DoneStatus::Divergence,
                            stops: self.stops,
                        });
                        return Ok(DoneStatus::Divergence);
                    }
                    sink(&Event::FinishOk {
                        c_func: c_func.clone(),
                        rust_func: r_func.clone(),
                        return_value: c_rv,
                    });
                    // After finish, continue both to the next stop.
                    c_stop = self.c.cont(self.opts.timeout)?;
                    r_stop = self.rust.cont(self.opts.timeout)?;
                    self.stops += 1;
                    continue;
                }
            }

            // Default: continue to next breakpoint on both sides.
            c_stop = self.c.cont(self.opts.timeout)?;
            r_stop = self.rust.cont(self.opts.timeout)?;
            self.stops += 1;
        }
    }

    fn run_trace(&mut self, mut sink: EventSink) -> Result<DoneStatus> {
        sink(&Event::Started {
            c_label: self.c.label().to_string(),
            rust_label: self.rust.label().to_string(),
        });

        let entry = self
            .opts
            .trace_entry
            .clone()
            .ok_or_else(|| anyhow::anyhow!("trace_mode requires trace_entry or sync_points"))?;

        self.c.configure_for_comparison()?;
        self.rust.configure_for_comparison()?;

        for pat in &self.opts.skip_c_funcs {
            self.c.skip_function(pat).ok();
        }
        for pat in &self.opts.skip_rust_funcs {
            self.rust.skip_function(pat).ok();
        }
        for pat in &self.opts.skip_c_files {
            self.c.skip_file(pat).ok();
        }
        for pat in &self.opts.skip_rust_files {
            self.rust.skip_file(pat).ok();
        }

        self.c.set_breakpoint(&entry.c_loc)?;
        self.rust.set_breakpoint(&entry.rust_loc)?;

        let c_start = self.c.run(self.opts.timeout)?;
        let r_start = self.rust.run(self.opts.timeout)?;
        self.stops += 1;

        let mut last_c_func = c_start
            .frame
            .as_ref()
            .map(|f| f.func.clone())
            .unwrap_or_default();
        let mut last_r_func = r_start
            .frame
            .as_ref()
            .map(|f| f.func.clone())
            .unwrap_or_default();

        // Compare initial entry.
        if !self.opts.name_map.equivalent(&last_c_func, &last_r_func) {
            let (c_bt, r_bt) = self.both_backtraces();
            sink(&Event::Divergence {
                reason: DivergenceReason::FuncMismatch {
                    c: last_c_func,
                    rust: last_r_func,
                },
                c_frame: c_start.frame,
                rust_frame: r_start.frame,
                c_backtrace: c_bt,
                rust_backtrace: r_bt,
                last_matched: self.last_matched.clone(),
            });
            sink(&Event::Done {
                status: DoneStatus::Divergence,
                stops: self.stops,
            });
            return Ok(DoneStatus::Divergence);
        }
        self.last_matched
            .push((last_c_func.clone(), last_r_func.clone()));

        // Sliding-window of recently-entered funcs for reorder tolerance.
        let win = self.opts.reorder_window;
        let mut c_queue: std::collections::VecDeque<String> = Default::default();
        let mut r_queue: std::collections::VecDeque<String> = Default::default();

        loop {
            if self.stops >= self.opts.max_steps {
                sink(&Event::Done {
                    status: DoneStatus::MaxSteps,
                    stops: self.stops,
                });
                return Ok(DoneStatus::MaxSteps);
            }

            let c_s = step_to_new_frame(&mut self.c, &mut last_c_func, self.opts.timeout)?;
            let r_s = step_to_new_frame(&mut self.rust, &mut last_r_func, self.opts.timeout)?;
            self.stops += 1;

            if let Some(status) = exit_status(&c_s, &r_s) {
                if status != DoneStatus::Equivalent {
                    let which = if is_exit(&c_s) { Side::C } else { Side::Rust };
                    let reason = if is_exit(&c_s) {
                        c_s.reason.clone()
                    } else {
                        r_s.reason.clone()
                    };
                    let (c_bt, r_bt) = self.both_backtraces();
                    sink(&Event::Divergence {
                        reason: DivergenceReason::OneExitedEarly { which, reason },
                        c_frame: c_s.frame,
                        rust_frame: r_s.frame,
                        c_backtrace: c_bt,
                        rust_backtrace: r_bt,
                        last_matched: self.last_matched.clone(),
                    });
                    sink(&Event::Done {
                        status: DoneStatus::Divergence,
                        stops: self.stops,
                    });
                    return Ok(DoneStatus::Divergence);
                }
                sink(&Event::Done {
                    status: DoneStatus::Equivalent,
                    stops: self.stops,
                });
                return Ok(DoneStatus::Equivalent);
            }

            let c_func = c_s
                .frame
                .as_ref()
                .map(|f| f.func.clone())
                .unwrap_or_default();
            let r_func = r_s
                .frame
                .as_ref()
                .map(|f| f.func.clone())
                .unwrap_or_default();

            if self.opts.name_map.equivalent(&c_func, &r_func) {
                sink(&Event::StepOk {
                    c_func: c_func.clone(),
                    rust_func: r_func.clone(),
                });
                self.last_matched.push((c_func, r_func));
                c_queue.clear();
                r_queue.clear();
                continue;
            }

            // Try reorder within window.
            if win > 0 {
                c_queue.push_back(c_func.clone());
                r_queue.push_back(r_func.clone());
                if c_queue.len() > win && r_queue.len() > win {
                    // Search for any pair of matches across the queues.
                    if let Some((ci, ri)) = find_match(&c_queue, &r_queue, &self.opts.name_map) {
                        // Drain the queues up through the matched indices.
                        for _ in 0..=ci {
                            c_queue.pop_front();
                        }
                        for _ in 0..=ri {
                            r_queue.pop_front();
                        }
                        continue;
                    }
                }
            }

            // Divergence.
            let (c_bt, r_bt) = self.both_backtraces();
            sink(&Event::Divergence {
                reason: DivergenceReason::FuncMismatch {
                    c: c_func,
                    rust: r_func,
                },
                c_frame: c_s.frame,
                rust_frame: r_s.frame,
                c_backtrace: c_bt,
                rust_backtrace: r_bt,
                last_matched: self.last_matched.clone(),
            });
            sink(&Event::Done {
                status: DoneStatus::Divergence,
                stops: self.stops,
            });
            return Ok(DoneStatus::Divergence);
        }
    }

    fn find_sync_point(&self, c_func: &str) -> Option<&SyncPoint> {
        self.opts
            .sync_points
            .iter()
            .find(|sp| sync_point_matches(&sp.c_loc, c_func))
    }

    fn both_backtraces(&mut self) -> (Vec<Frame>, Vec<Frame>) {
        let c = self.c.backtrace().unwrap_or_default();
        let r = self.rust.backtrace().unwrap_or_default();
        (c, r)
    }

    pub fn quit(self) -> Result<()> {
        self.c.quit()?;
        self.rust.quit()?;
        Ok(())
    }
}

fn is_exit(s: &StopEvent) -> bool {
    matches!(
        s.reason.as_str(),
        "exited-normally" | "exited" | "exited-signalled"
    )
}

fn exit_status(c: &StopEvent, r: &StopEvent) -> Option<DoneStatus> {
    match (is_exit(c), is_exit(r)) {
        (true, true) => Some(DoneStatus::Equivalent),
        (true, false) | (false, true) => Some(DoneStatus::Divergence),
        _ => None,
    }
}

fn step_to_new_frame(
    d: &mut Driver,
    last_func: &mut String,
    timeout: Duration,
) -> Result<StopEvent> {
    // Step until func changes or program exits. Guard against pathological
    // loops with a generous cap — real debug step counts within a function
    // body stay tiny.
    for _ in 0..10_000 {
        let s = d.step_into(timeout)?;
        if is_exit(&s) {
            return Ok(s);
        }
        let cur = s
            .frame
            .as_ref()
            .map(|f| f.func.clone())
            .unwrap_or_default();
        if cur != *last_func {
            *last_func = cur;
            return Ok(s);
        }
    }
    anyhow::bail!("step_to_new_frame: no frame change in 10k steps")
}

fn find_match(
    c_queue: &std::collections::VecDeque<String>,
    r_queue: &std::collections::VecDeque<String>,
    name_map: &NameMap,
) -> Option<(usize, usize)> {
    for (ci, c) in c_queue.iter().enumerate() {
        for (ri, r) in r_queue.iter().enumerate() {
            if name_map.equivalent(c, r) {
                return Some((ci, ri));
            }
        }
    }
    None
}

fn compare_args(
    c_args: &[Arg],
    r_args: &[Arg],
    arg_map: Option<&Vec<(String, String)>>,
) -> (bool, Vec<ArgDiff>) {
    let mut diffs = Vec::new();
    if let Some(map) = arg_map {
        // Explicit mapping: only compare listed pairs. Missing arg on either
        // side is a diff (value=None), but total arg counts may legitimately
        // differ because the user chose a subset.
        for (c_name, r_name) in map {
            let c_val = c_args.iter().find(|a| &a.name == c_name).and_then(|a| a.value.clone());
            let r_val = r_args.iter().find(|a| &a.name == r_name).and_then(|a| a.value.clone());
            if c_val != r_val {
                diffs.push(ArgDiff {
                    name_c: c_name.clone(),
                    name_rust: r_name.clone(),
                    value_c: c_val,
                    value_rust: r_val,
                });
            }
        }
        let matched = diffs.is_empty();
        return (matched, diffs);
    }

    // Positional: compare up to min length, then synthesize diffs for the
    // excess args on whichever side is longer so consumers always get an
    // actionable arg_diffs payload when args_matched=false.
    let n = c_args.len().min(r_args.len());
    for i in 0..n {
        if c_args[i].value != r_args[i].value {
            diffs.push(ArgDiff {
                name_c: c_args[i].name.clone(),
                name_rust: r_args[i].name.clone(),
                value_c: c_args[i].value.clone(),
                value_rust: r_args[i].value.clone(),
            });
        }
    }
    for i in n..c_args.len() {
        diffs.push(ArgDiff {
            name_c: c_args[i].name.clone(),
            name_rust: String::new(),
            value_c: c_args[i].value.clone(),
            value_rust: None,
        });
    }
    for i in n..r_args.len() {
        diffs.push(ArgDiff {
            name_c: String::new(),
            name_rust: r_args[i].name.clone(),
            value_c: None,
            value_rust: r_args[i].value.clone(),
        });
    }
    let matched = diffs.is_empty();
    (matched, diffs)
}

/// Match a configured sync-point `c_loc` against a function name from a
/// stop event. Accepts either an exact function name (`foo`) or a
/// `file:func` style location (`src/foo.c:foo`). Critically, it does NOT
/// accept arbitrary suffixes — `foo_parse` must not satisfy a sync point
/// configured for `parse`.
fn sync_point_matches(c_loc: &str, c_func: &str) -> bool {
    if c_loc == c_func {
        return true;
    }
    // `file:func` form: the function component is the tail after the last ':'.
    if let Some((_, tail)) = c_loc.rsplit_once(':') {
        return tail == c_func;
    }
    false
}

#[cfg(test)]
mod tests {
    //! Unit tests for the free helpers in this module.  Integration tests
    //! (spawning gdb) live under `tests/`.
    use super::*;
    use crate::session::Arg;

    fn a(name: &str, value: &str) -> Arg {
        Arg {
            name: name.to_string(),
            value: Some(value.to_string()),
        }
    }

    // ---- sync_point_matches --------------------------------------------

    #[test]
    fn sync_point_matches_exact() {
        assert!(sync_point_matches("parse", "parse"));
    }

    #[test]
    fn sync_point_matches_file_prefix() {
        assert!(sync_point_matches("parser.c:parse", "parse"));
        assert!(sync_point_matches("src/lib/parser.c:parse", "parse"));
    }

    #[test]
    fn sync_point_no_false_positive_on_suffix() {
        // Regression: the old impl used bare ends_with and would match
        // any function whose name ended in `parse`.
        assert!(!sync_point_matches("parse", "foo_parse"));
        assert!(!sync_point_matches("parser.c:parse", "foo_parse"));
    }

    #[test]
    fn sync_point_distinct_funcs_do_not_match() {
        assert!(!sync_point_matches("parse", "emit"));
        assert!(!sync_point_matches("parser.c:parse", "emit"));
    }

    // ---- compare_args: positional --------------------------------------

    #[test]
    fn positional_both_empty_is_match() {
        let (ok, d) = compare_args(&[], &[], None);
        assert!(ok);
        assert!(d.is_empty());
    }

    #[test]
    fn positional_equal_values_match() {
        let (ok, d) = compare_args(&[a("n", "5"), a("m", "7")], &[a("n", "5"), a("m", "7")], None);
        assert!(ok);
        assert!(d.is_empty());
    }

    #[test]
    fn positional_value_mismatch_emits_diff() {
        let (ok, d) = compare_args(&[a("n", "5")], &[a("n", "6")], None);
        assert!(!ok);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].value_c.as_deref(), Some("5"));
        assert_eq!(d[0].value_rust.as_deref(), Some("6"));
    }

    #[test]
    fn positional_extra_c_arg_emits_synthetic_diff() {
        // Regression: previously args_matched=false with empty arg_diffs —
        // no information for the consumer.
        let (ok, d) = compare_args(&[a("n", "5"), a("extra", "99")], &[a("n", "5")], None);
        assert!(!ok);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].name_c, "extra");
        assert_eq!(d[0].name_rust, "");
        assert_eq!(d[0].value_c.as_deref(), Some("99"));
        assert!(d[0].value_rust.is_none());
    }

    #[test]
    fn positional_extra_rust_arg_emits_synthetic_diff() {
        let (ok, d) = compare_args(&[a("n", "5")], &[a("n", "5"), a("extra", "99")], None);
        assert!(!ok);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].name_c, "");
        assert_eq!(d[0].name_rust, "extra");
        assert!(d[0].value_c.is_none());
        assert_eq!(d[0].value_rust.as_deref(), Some("99"));
    }

    // ---- compare_args: explicit arg_map --------------------------------

    #[test]
    fn arg_map_exact_match() {
        let map = vec![("n".to_string(), "n".to_string())];
        let (ok, d) = compare_args(&[a("n", "5")], &[a("n", "5")], Some(&map));
        assert!(ok);
        assert!(d.is_empty());
    }

    #[test]
    fn arg_map_renamed_match() {
        let map = vec![("cnt".to_string(), "count".to_string())];
        let (ok, d) = compare_args(&[a("cnt", "5")], &[a("count", "5")], Some(&map));
        assert!(ok);
        assert!(d.is_empty());
    }

    #[test]
    fn arg_map_subset_ok_even_when_total_args_differ() {
        // Regression: the old impl required `c_args.len() == r_args.len()`
        // even when arg_map specifies a subset.
        let map = vec![("n".to_string(), "n".to_string())];
        let c = [a("n", "5"), a("ctx", "0x1")];
        let r = [a("n", "5")];
        let (ok, d) = compare_args(&c, &r, Some(&map));
        assert!(ok, "arg_map subset match should succeed even if arg counts differ");
        assert!(d.is_empty());
    }

    #[test]
    fn arg_map_detects_value_mismatch() {
        let map = vec![("n".to_string(), "n".to_string())];
        let (ok, d) = compare_args(&[a("n", "5")], &[a("n", "6")], Some(&map));
        assert!(!ok);
        assert_eq!(d.len(), 1);
    }

    #[test]
    fn arg_map_missing_on_one_side_is_diff() {
        let map = vec![("n".to_string(), "n".to_string())];
        let (ok, d) = compare_args(&[a("n", "5")], &[], Some(&map));
        assert!(!ok);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].value_c.as_deref(), Some("5"));
        assert!(d[0].value_rust.is_none());
    }

    // ---- NameMap::equivalent -------------------------------------------

    #[test]
    fn name_map_empty_requires_exact_match() {
        let nm = NameMap::default();
        assert!(nm.equivalent("foo", "foo"));
        assert!(!nm.equivalent("foo", "bar"));
    }

    #[test]
    fn name_map_regex_pair_matches() {
        let nm = NameMap {
            pairs: vec![(
                Regex::new(r"^foo$").unwrap(),
                Regex::new(r"^(?:.+::)?foo$").unwrap(),
            )],
        };
        assert!(nm.equivalent("foo", "foo"));
        assert!(nm.equivalent("foo", "mylib::foo"));
        assert!(!nm.equivalent("foo", "bar"));
    }

    #[test]
    fn name_map_multiple_pairs() {
        let nm = NameMap {
            pairs: vec![
                (Regex::new(r"^a$").unwrap(), Regex::new(r"^aa$").unwrap()),
                (Regex::new(r"^b$").unwrap(), Regex::new(r"^bb$").unwrap()),
            ],
        };
        assert!(nm.equivalent("a", "aa"));
        assert!(nm.equivalent("b", "bb"));
        assert!(!nm.equivalent("a", "bb")); // cross-match must not be allowed
    }

    // ---- find_match (reorder tolerance) --------------------------------

    #[test]
    fn find_match_returns_first_cross_pair() {
        use std::collections::VecDeque;
        let nm = NameMap::default();
        let c: VecDeque<String> = ["x", "y", "leaf"].iter().map(|s| s.to_string()).collect();
        let r: VecDeque<String> = ["leaf", "z"].iter().map(|s| s.to_string()).collect();
        let hit = find_match(&c, &r, &nm).expect("leaf should match");
        assert_eq!(c[hit.0], "leaf");
        assert_eq!(r[hit.1], "leaf");
    }

    #[test]
    fn find_match_none_when_disjoint() {
        use std::collections::VecDeque;
        let nm = NameMap::default();
        let c: VecDeque<String> = ["x", "y"].iter().map(|s| s.to_string()).collect();
        let r: VecDeque<String> = ["a", "b"].iter().map(|s| s.to_string()).collect();
        assert!(find_match(&c, &r, &nm).is_none());
    }

    #[test]
    fn find_match_uses_name_map() {
        use std::collections::VecDeque;
        let nm = NameMap {
            pairs: vec![(
                Regex::new(r"^leaf$").unwrap(),
                Regex::new(r"^(?:.+::)?leaf$").unwrap(),
            )],
        };
        let c: VecDeque<String> = ["x", "leaf"].iter().map(|s| s.to_string()).collect();
        let r: VecDeque<String> = ["callgraph::leaf"].iter().map(|s| s.to_string()).collect();
        let hit = find_match(&c, &r, &nm).expect("name-map match");
        assert_eq!(hit, (1, 0));
    }

    // ---- exit_status / is_exit -----------------------------------------

    fn stop(reason: &str) -> StopEvent {
        StopEvent {
            reason: reason.to_string(),
            frame: None,
            return_value: None,
        }
    }

    #[test]
    fn exit_status_both_exited_is_equivalent() {
        assert_eq!(
            exit_status(&stop("exited-normally"), &stop("exited-normally")),
            Some(DoneStatus::Equivalent)
        );
    }

    #[test]
    fn exit_status_one_side_exited_is_divergence() {
        assert_eq!(
            exit_status(&stop("exited-normally"), &stop("breakpoint-hit")),
            Some(DoneStatus::Divergence)
        );
        assert_eq!(
            exit_status(&stop("breakpoint-hit"), &stop("exited")),
            Some(DoneStatus::Divergence)
        );
    }

    #[test]
    fn exit_status_neither_exited_returns_none() {
        assert!(exit_status(&stop("breakpoint-hit"), &stop("end-stepping-range")).is_none());
    }

    #[test]
    fn is_exit_recognizes_all_variants() {
        assert!(is_exit(&stop("exited-normally")));
        assert!(is_exit(&stop("exited")));
        assert!(is_exit(&stop("exited-signalled")));
        assert!(!is_exit(&stop("breakpoint-hit")));
        assert!(!is_exit(&stop("end-stepping-range")));
    }
}
