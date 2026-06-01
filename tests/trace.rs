//! Phase 4 end-to-end: exercise trace mode on a matched C+Rust pair where
//! the call graphs diverge (C calls branch_a; Rust calls branch_b).

use gdb_translation_verifier::compare::{
    Comparator, CompareOptions, DivergenceReason, DoneStatus, Event, NameMap, TraceEntry,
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
    let d = std::env::temp_dir().join("gdb-tv-trace");
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn has_tools() -> bool {
    Command::new("gdb").arg("--version").output().is_ok()
        && Command::new("cc").arg("--version").output().is_ok()
        && Command::new("rustc").arg("--version").output().is_ok()
}

fn name_map() -> NameMap {
    // Rust debug-info names may include a module prefix like `callgraph::leaf`.
    NameMap {
        pairs: vec![
            (
                Regex::new(r"^leaf$").unwrap(),
                Regex::new(r"^(?:.+::)?leaf$").unwrap(),
            ),
            (
                Regex::new(r"^branch_a$").unwrap(),
                Regex::new(r"^(?:.+::)?branch_a$").unwrap(),
            ),
            (
                Regex::new(r"^branch_b$").unwrap(),
                Regex::new(r"^(?:.+::)?branch_b$").unwrap(),
            ),
            (
                Regex::new(r"^entry$").unwrap(),
                Regex::new(r"^(?:.+::)?entry$").unwrap(),
            ),
        ],
    }
}

#[test]
fn trace_detects_callgraph_divergence() {
    if !has_tools() {
        return;
    }
    let c_bin = {
        let bin = out_dir().join("callgraph_c");
        let st = Command::new("cc")
            .args(["-O0", "-g", "-o"])
            .arg(&bin)
            .arg(fixtures_dir().join("callgraph.c"))
            .status()
            .unwrap();
        assert!(st.success());
        bin
    };
    let r_bin = {
        let bin = out_dir().join("callgraph_rs");
        let st = Command::new("rustc")
            .args(["-g", "-C", "opt-level=0", "-C", "debuginfo=2", "-o"])
            .arg(&bin)
            .arg(fixtures_dir().join("callgraph.rs"))
            .status()
            .unwrap();
        assert!(st.success());
        bin
    };

    let c = Driver::spawn("c", &c_bin, &[]).unwrap();
    let r = Driver::spawn("rust", &r_bin, &[]).unwrap();

    let opts = CompareOptions {
        trace_mode: true,
        trace_entry: Some(TraceEntry {
            c_loc: "entry".into(),
            rust_loc: "entry".into(),
        }),
        name_map: name_map(),
        timeout: Duration::from_secs(10),
        max_steps: 200,
        ..Default::default()
    };

    let events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
    let ev = events.clone();

    let mut cmp = Comparator::new(c, r, opts);
    let status = cmp
        .run(Box::new(move |e| ev.lock().unwrap().push(e.clone())))
        .expect("run");

    assert_eq!(status, DoneStatus::Divergence);

    let events = events.lock().unwrap();
    let reason = events
        .iter()
        .find_map(|e| match e {
            Event::Divergence { reason, .. } => Some(reason.clone()),
            _ => None,
        })
        .expect("divergence");
    match reason {
        DivergenceReason::FuncMismatch { c, rust } => {
            // C should be branch_a; Rust should be (some form of) branch_b.
            assert_eq!(c, "branch_a", "c side func mismatch: {c}");
            assert!(
                rust.ends_with("branch_b"),
                "rust side should be branch_b-like: {rust}"
            );
        }
        other => panic!("unexpected reason: {other:?}"),
    }

    cmp.quit().ok();
}
