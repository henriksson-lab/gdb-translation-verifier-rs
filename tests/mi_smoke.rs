//! Phase 1 + 2 smoke test: spawn real gdb on a tiny C binary, exercise the
//! MI driver and the session-level stepping primitives end-to-end.

use gdb_translation_verifier::mi::driver::Driver;
use gdb_translation_verifier::mi::record::{ResultClass, Value};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

fn compile_hello() -> PathBuf {
    let out_dir = std::env::temp_dir().join("gdb-tv-test");
    std::fs::create_dir_all(&out_dir).unwrap();
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hello.c");
    let bin = out_dir.join("hello");
    let status = Command::new("cc")
        .args(["-O0", "-g", "-o"])
        .arg(&bin)
        .arg(&src)
        .status()
        .expect("cc");
    assert!(status.success());
    bin
}

fn has_gdb() -> bool {
    Command::new("gdb")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[test]
fn driver_breakpoint_and_run_raw() {
    if !has_gdb() {
        return;
    }
    let bin = compile_hello();
    let mut d = Driver::spawn("c", &bin, &[]).unwrap();
    d.configure_for_comparison().unwrap();

    d.set_breakpoint("add").unwrap();
    let stop = d.run(Duration::from_secs(10)).unwrap();
    assert_eq!(stop.reason, "breakpoint-hit");
    let frame = stop.frame.expect("frame");
    assert_eq!(frame.func, "add");

    // args-with-values
    let args = d.all_frame_args().unwrap();
    assert!(!args.is_empty());
    let names: Vec<&str> = args[0].iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, vec!["a", "b"]);
    let values: Vec<Option<&str>> = args[0].iter().map(|a| a.value.as_deref()).collect();
    assert_eq!(values, vec![Some("2"), Some("3")]);

    // backtrace
    let bt = d.backtrace().unwrap();
    assert_eq!(bt[0].func, "add");
    assert!(bt.iter().any(|f| f.func == "main"));

    // finish -> should land back in main with return-value=5
    let stop = d.finish(Duration::from_secs(10)).unwrap();
    assert_eq!(stop.reason, "function-finished");
    assert_eq!(stop.return_value.as_deref(), Some("5"));
    assert_eq!(stop.frame.as_ref().unwrap().func, "main");

    // continue to program exit
    let stop = d.cont(Duration::from_secs(10)).unwrap();
    assert_eq!(stop.reason, "exited-normally");
    d.quit().unwrap();
}

#[test]
fn step_into_helper_chain() {
    if !has_gdb() {
        return;
    }
    let bin = compile_hello();
    let mut d = Driver::spawn("c", &bin, &[]).unwrap();
    d.configure_for_comparison().unwrap();

    // Break at main entry.
    d.set_breakpoint("main").unwrap();
    let _stop = d.run(Duration::from_secs(10)).unwrap();

    // Step through main; we should eventually see add and mul as function entries.
    let mut seen_funcs: Vec<String> = Vec::new();
    for _ in 0..50 {
        let stop = d.step_into(Duration::from_secs(5)).unwrap();
        if stop.reason == "exited-normally" {
            break;
        }
        if let Some(f) = &stop.frame {
            seen_funcs.push(f.func.clone());
        }
    }
    assert!(
        seen_funcs.iter().any(|f| f == "add"),
        "never saw add in: {seen_funcs:?}"
    );
    assert!(
        seen_funcs.iter().any(|f| f == "mul"),
        "never saw mul in: {seen_funcs:?}"
    );

    d.quit().unwrap();
}

#[test]
fn raw_mi_still_usable() {
    // Keep a test that exercises the low-level send() path for regressions.
    if !has_gdb() {
        return;
    }
    let bin = compile_hello();
    let mut d = Driver::spawn("c", &bin, &[]).unwrap();
    let r = d.send("-gdb-set mi-async on").unwrap();
    assert_eq!(r.class, ResultClass::Done);
    let bp = d.send("-break-insert main").unwrap();
    assert!(matches!(bp.payload.get("bkpt"), Some(Value::Tuple(_))));
    d.quit().unwrap();
}
