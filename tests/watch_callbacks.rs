//! Integration test: callback-based watches should surface a watch mismatch
//! without relying on debugger expression syntax.

use gdb_translation_verifier::compare::{
    Comparator, CompareOptions, DivergenceReason, DoneStatus, Event, NameMap, SyncPoint,
    WatchCallback,
};
use gdb_translation_verifier::mi::driver::Driver;
use gdb_translation_verifier::session::StopEvent;
use regex::Regex;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn out_dir() -> PathBuf {
    let d = std::env::temp_dir().join("gdb-tv-watch-callbacks");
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

fn strict_name_map() -> NameMap {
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

fn arg_value(stop: &StopEvent, name: &str) -> Option<String> {
    stop.frame
        .as_ref()?
        .args
        .iter()
        .find(|arg| arg.name == name)
        .and_then(|arg| arg.value.clone())
}

#[test]
fn callback_watch_can_drive_divergence() {
    if !has_tools() {
        eprintln!("skipping: toolchain missing");
        return;
    }

    let c_bin = compile_c();
    let r_bin = compile_rust();

    let c = Driver::spawn("c", &c_bin, &[]).unwrap();
    let r = Driver::spawn("rust", &r_bin, &[]).unwrap();

    let opts = CompareOptions::new()
        .with_sync_point(
            SyncPoint::new("compute", "compute")
                .with_arg_map("n", "n")
                .with_watch_callback(WatchCallback::new(
                    "n",
                    "n_plus_one",
                    Arc::new(|_, stop| Ok(arg_value(stop, "n"))),
                    Arc::new(|_, stop| {
                        let n = arg_value(stop, "n")
                            .and_then(|v| v.parse::<i32>().ok())
                            .map(|v| (v + 1).to_string());
                        Ok(n)
                    }),
                )),
        )
        .with_name_map(strict_name_map())
        .with_timeout(Duration::from_secs(10))
        .with_max_steps(50);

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
    let watch_diffs = events
        .iter()
        .find_map(|e| match e {
            Event::Divergence {
                reason: DivergenceReason::WatchMismatch { diffs, .. },
                ..
            } => Some(diffs.clone()),
            _ => None,
        })
        .expect("watch_mismatch divergence");

    assert_eq!(watch_diffs.len(), 1);
    assert_eq!(watch_diffs[0].expr_c, "n");
    assert_eq!(watch_diffs[0].expr_rust, "n_plus_one");
    assert_eq!(watch_diffs[0].value_c.as_deref(), Some("5"));
    assert_eq!(watch_diffs[0].value_rust.as_deref(), Some("6"));

    cmp.quit().ok();
}
