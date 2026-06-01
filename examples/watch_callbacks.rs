use anyhow::Result;
use gdb_translation_verifier::compare::{Comparator, CompareOptions, SyncPoint, WatchCallback};
use gdb_translation_verifier::mi::driver::Driver;
use gdb_translation_verifier::session::StopEvent;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn arg_value(stop: &StopEvent, name: &str) -> Option<String> {
    stop.frame
        .as_ref()?
        .args
        .iter()
        .find(|arg| arg.name == name)
        .and_then(|arg| arg.value.clone())
}

fn main() -> Result<()> {
    let c = Driver::spawn("c", Path::new("/path/to/c-binary"), &["input.dat".into()])?;
    let rust = Driver::spawn(
        "rust",
        Path::new("/path/to/rust-binary"),
        &["input.dat".into()],
    )?;

    let opts = CompareOptions::new()
        .with_sync_point(
            SyncPoint::new(
                "BLAST_GreedyGappedAlignment",
                "newblast::greedy_align_with_seed",
            )
            .with_conditions(
                "q_off == 994 && s_off == 3897720",
                "q_seed == 994 && s_seed == 3897720",
            )
            .with_watch_callback(WatchCallback::new(
                "chunk_local_s_off",
                "normalized_s_seed",
                Arc::new(|_, stop| Ok(arg_value(stop, "s_off"))),
                Arc::new(|_, stop| {
                    let normalized = arg_value(stop, "s_seed")
                        .and_then(|v| v.parse::<i64>().ok())
                        .map(|v| (v - 3_897_404).to_string());
                    Ok(normalized)
                }),
            )),
        )
        .try_with_name_map_pair(
            r"^BLAST_GreedyGappedAlignment$",
            r"^(?:.+::)?greedy_align_with_seed$",
        )?
        .with_timeout(Duration::from_secs(30))
        .with_max_steps(10_000);

    let mut cmp = Comparator::new(c, rust, opts);
    let _status = cmp.run(Box::new(|event| {
        println!("{}", serde_json::to_string(event).unwrap());
    }))?;
    cmp.quit()?;
    Ok(())
}
