//! Phase 3 end-to-end test: build a matched C+Rust pair with a planted
//! divergence on the second `helper` call (n=4) and verify the tool
//! localizes it via return-value comparison.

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
    let d = std::env::temp_dir().join("gdb-tv-diverge");
    std::fs::create_dir_all(&d).unwrap();
    d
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

fn has_tools() -> bool {
    Command::new("gdb").arg("--version").output().is_ok()
        && Command::new("cc").arg("--version").output().is_ok()
        && Command::new("rustc").arg("--version").output().is_ok()
}

#[test]
fn detects_return_value_divergence() {
    if !has_tools() {
        eprintln!("skipping: toolchain missing");
        return;
    }

    let c_bin = compile_c();
    let r_bin = compile_rust();

    let c = Driver::spawn("c", &c_bin, &[]).unwrap();
    let r = Driver::spawn("rust", &r_bin, &[]).unwrap();

    let opts = CompareOptions {
        sync_points: vec![
            SyncPoint {
                c_loc: "compute".into(),
                rust_loc: "compute".into(),
                c_condition: None,
                rust_condition: None,
                compare_return: false,
                arg_map: vec![("n".into(), "n".into())],
                watch_map: vec![],
                watch_callbacks: vec![],
            },
            SyncPoint {
                c_loc: "helper".into(),
                rust_loc: "helper".into(),
                c_condition: None,
                rust_condition: None,
                compare_return: true,
                arg_map: vec![("n".into(), "n".into())],
                watch_map: vec![],
                watch_callbacks: vec![],
            },
        ],
        name_map: NameMap {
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
        },
        timeout: Duration::from_secs(10),
        max_steps: 200,
        trace_mode: false,
        reorder_window: 0,
        skip_c_funcs: vec![],
        skip_rust_funcs: vec![],
        skip_c_files: vec![],
        skip_rust_files: vec![],
        trace_entry: None,
    };

    let events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_ref = events.clone();

    let mut cmp = Comparator::new(c, r, opts);
    let status = cmp
        .run(Box::new(move |e: &Event| {
            ev_ref.lock().unwrap().push(e.clone());
        }))
        .expect("run");

    assert_eq!(status, DoneStatus::Divergence);

    let events = events.lock().unwrap();
    // Expect sync on compute(5), sync on helper(5), finish_ok(10),
    // sync on helper(4), then divergence on return value (8 vs 12).
    let divergence = events
        .iter()
        .find_map(|e| match e {
            Event::Divergence { reason, .. } => Some(reason.clone()),
            _ => None,
        })
        .expect("divergence event");

    match divergence {
        DivergenceReason::ReturnValueMismatch { func, c, rust } => {
            assert_eq!(func, "helper");
            assert_eq!(c, "8");
            assert_eq!(rust, "12");
        }
        other => panic!("unexpected divergence: {other:?}"),
    }

    // Verify at least one FinishOk event (for the n=5 helper call, return=10).
    let first_finish = events.iter().find_map(|e| match e {
        Event::FinishOk { return_value, .. } => Some(return_value.clone()),
        _ => None,
    });
    assert_eq!(first_finish.as_deref(), Some("10"));

    cmp.quit().ok();
}
