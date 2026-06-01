//! Integration test: when the paired breakpoints for the first sync point
//! stop at two functions the name-map does not consider equivalent, the
//! tool must emit a `FuncMismatch` divergence at the very first sync and
//! exit with `DoneStatus::Divergence`.
//!
//! Also: a positional-arg run (no `arg_map`) on a known-good pair syncs
//! successfully and does not emit spurious arg diffs.

use gdb_translation_verifier::compare::{
    Comparator, CompareOptions, DivergenceReason, DoneStatus, Event, NameMap, SyncPoint,
};
use gdb_translation_verifier::mi::driver::Driver;
use regex::Regex;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn out_dir() -> PathBuf {
    let d = std::env::temp_dir().join("gdb-tv-imm");
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn has_tools() -> bool {
    Command::new("gdb").arg("--version").output().is_ok()
        && Command::new("cc").arg("--version").output().is_ok()
        && Command::new("rustc").arg("--version").output().is_ok()
}

fn compile_c() -> PathBuf {
    let bin = out_dir().join("diverge_c");
    let status = Command::new("cc")
        .args(["-O0", "-g", "-fno-omit-frame-pointer", "-o"])
        .arg(&bin)
        .arg(fixtures_dir().join("diverge.c"))
        .status()
        .expect("cc");
    assert!(status.success());
    bin
}

fn compile_rust() -> PathBuf {
    let bin = out_dir().join("diverge_rs");
    let status = Command::new("rustc")
        .args([
            "-g",
            "-C",
            "opt-level=0",
            "-C",
            "debuginfo=2",
            "-C",
            "force-frame-pointers=yes",
            "-o",
        ])
        .arg(&bin)
        .arg(fixtures_dir().join("diverge.rs"))
        .status()
        .expect("rustc");
    assert!(status.success());
    bin
}

fn strict_name_map() -> NameMap {
    // Strict: only same-name pairs equivalent. `compute` is NOT equivalent to `helper`.
    NameMap {
        pairs: vec![
            (
                Regex::new(r"^compute$").unwrap(),
                Regex::new(r"^(?:.+::)?compute$").unwrap(),
            ),
            (
                Regex::new(r"^helper$").unwrap(),
                Regex::new(r"^(?:.+::)?helper$").unwrap(),
            ),
        ],
    }
}

#[test]
fn immediate_func_mismatch_at_first_sync() {
    if !has_tools() {
        eprintln!("skipping: toolchain missing");
        return;
    }

    let c_bin = compile_c();
    let r_bin = compile_rust();

    let c = Driver::spawn("c", &c_bin, &[]).unwrap();
    let r = Driver::spawn("rust", &r_bin, &[]).unwrap();

    // Intentionally misconfigured: pair C's `compute` with Rust's `helper`.
    // Both breakpoints are set; both sides stop at *different* functions
    // because that's what we told each side to break on. The tool must
    // detect this as a FuncMismatch at the first sync.
    let opts = CompareOptions {
        sync_points: vec![SyncPoint {
            c_loc: "compute".into(),
            rust_loc: "helper".into(),
            c_condition: None,
            rust_condition: None,
            compare_return: false,
            arg_map: vec![],
            watch_map: vec![],
            watch_callbacks: vec![],
        }],
        name_map: strict_name_map(),
        timeout: Duration::from_secs(10),
        max_steps: 50,
        trace_mode: false,
        reorder_window: 0,
        skip_c_funcs: vec![],
        skip_rust_funcs: vec![],
        skip_c_files: vec![],
        skip_rust_files: vec![],
        trace_entry: None,
    };

    let events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
    let ev = events.clone();

    let mut cmp = Comparator::new(c, r, opts);
    let status = cmp
        .run(Box::new(move |e: &Event| {
            ev.lock().unwrap().push(e.clone());
        }))
        .expect("run");

    assert_eq!(status, DoneStatus::Divergence);

    let events = events.lock().unwrap();
    let (c_name, r_name) = events
        .iter()
        .find_map(|e| match e {
            Event::Divergence {
                reason: DivergenceReason::FuncMismatch { c, rust },
                ..
            } => Some((c.clone(), rust.clone())),
            _ => None,
        })
        .expect("func_mismatch divergence");
    assert_eq!(c_name, "compute");
    assert!(r_name.ends_with("helper"), "rust func was {r_name}");

    // No SyncOk event should have been emitted before divergence.
    assert!(
        !events.iter().any(|e| matches!(e, Event::SyncOk { .. })),
        "did not expect any SyncOk before divergence"
    );

    cmp.quit().ok();
}

#[test]
fn positional_arg_compare_succeeds_on_matched_pair() {
    if !has_tools() {
        eprintln!("skipping: toolchain missing");
        return;
    }

    let c_bin = compile_c();
    let r_bin = compile_rust();

    let c = Driver::spawn("c", &c_bin, &[]).unwrap();
    let r = Driver::spawn("rust", &r_bin, &[]).unwrap();

    // No arg_map → positional comparison. helper(n) on both sides gets n=5
    // at the first entry; positional compare should say args_matched=true.
    let opts = CompareOptions {
        sync_points: vec![SyncPoint {
            c_loc: "compute".into(),
            rust_loc: "compute".into(),
            c_condition: None,
            rust_condition: None,
            compare_return: false,
            arg_map: vec![],
            watch_map: vec![],
            watch_callbacks: vec![],
        }],
        name_map: strict_name_map(),
        timeout: Duration::from_secs(10),
        max_steps: 50,
        trace_mode: false,
        reorder_window: 0,
        skip_c_funcs: vec![],
        skip_rust_funcs: vec![],
        skip_c_files: vec![],
        skip_rust_files: vec![],
        trace_entry: None,
    };

    let events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
    let ev = events.clone();

    let mut cmp = Comparator::new(c, r, opts);
    let _ = cmp
        .run(Box::new(move |e: &Event| {
            ev.lock().unwrap().push(e.clone());
        }))
        .expect("run");

    let events = events.lock().unwrap();
    let sync = events
        .iter()
        .find_map(|e| match e {
            Event::SyncOk {
                c_func,
                args_matched,
                arg_diffs,
                ..
            } if c_func == "compute" => Some((*args_matched, arg_diffs.clone())),
            _ => None,
        })
        .expect("sync_ok on compute");
    assert!(
        sync.0,
        "positional compare should match on compute(n=5); diffs={:?}",
        sync.1
    );
    assert!(sync.1.is_empty());

    cmp.quit().ok();
}
