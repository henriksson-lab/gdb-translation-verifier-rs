use anyhow::{anyhow, bail, Context, Result};
use clap::Parser;
use gdb_translation_verifier::compare::{
    Comparator, CompareOptions, DoneStatus, Event, NameMap, SyncPoint, TraceEntry,
};
use gdb_translation_verifier::config::{Config, EntrySpec, NameMapSpec, SyncSpec};
use gdb_translation_verifier::mi::driver::Driver;
use regex::Regex;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Step two debuggees (one C/C++, one Rust) through GDB in parallel and
/// report the first point of behavioral divergence. WARNING: multithreaded
/// targets are NOT supported — run both binaries in a single-threaded
/// configuration or results will be unreliable.
#[derive(Parser, Debug)]
#[command(version, about)]
struct Cli {
    /// TOML config file supplying defaults. CLI flags override scalars;
    /// vector fields (args, skip lists, sync, name-map) are appended.
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Path to the C/C++ reference binary (built with -g).
    #[arg(long, value_name = "PATH")]
    c_bin: Option<PathBuf>,

    /// Path to the Rust port binary (built with debug info).
    #[arg(long, value_name = "PATH")]
    rust_bin: Option<PathBuf>,

    /// Argument for the C binary (may be repeated).
    #[arg(long = "c-arg", value_name = "ARG")]
    c_arg: Vec<String>,

    /// Argument for the Rust binary (may be repeated).
    #[arg(long = "rust-arg", value_name = "ARG")]
    rust_arg: Vec<String>,

    /// Sync-point pair: `C_FUNC=RUST_FUNC` or `C_FUNC=RUST_FUNC:return` to
    /// also compare return values after `-exec-finish`.
    #[arg(long = "sync", value_name = "C=RUST[:return]")]
    sync: Vec<String>,

    /// Trace-mode entry pair `C_FUNC=RUST_FUNC`.
    #[arg(long = "entry", value_name = "C=RUST")]
    entry: Option<String>,

    /// Enable trace mode (step-into on both sides, compare function-by-function).
    #[arg(long)]
    trace: bool,

    /// Function name-equivalence rule `C_REGEX=RUST_REGEX` (may be repeated).
    #[arg(long = "name-map", value_name = "C_RE=RUST_RE")]
    name_map: Vec<String>,

    /// GDB `skip function` pattern on the C side (may be repeated).
    #[arg(long = "skip-c-func", value_name = "NAME")]
    skip_c_func: Vec<String>,

    /// GDB `skip function` pattern on the Rust side (may be repeated).
    #[arg(long = "skip-rust-func", value_name = "NAME")]
    skip_rust_func: Vec<String>,

    /// GDB `skip file` glob on the C side (may be repeated).
    #[arg(long = "skip-c-file", value_name = "GLOB")]
    skip_c_file: Vec<String>,

    /// GDB `skip file` glob on the Rust side (may be repeated).
    #[arg(long = "skip-rust-file", value_name = "GLOB")]
    skip_rust_file: Vec<String>,

    /// Per-MI-command timeout in seconds.
    #[arg(long)]
    timeout: Option<u64>,

    /// Abort after this many stop events.
    #[arg(long)]
    max_steps: Option<u32>,

    /// Sliding-window size tolerating N out-of-order function entries in trace mode.
    #[arg(long)]
    reorder_window: Option<usize>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    eprintln!(
        "warning: multithreaded target programs are not supported. Run both \
         binaries in single-threaded mode or results will be unreliable."
    );
    match run(cli) {
        Ok(DoneStatus::Equivalent) => ExitCode::from(0),
        Ok(DoneStatus::Divergence) => ExitCode::from(1),
        Ok(DoneStatus::Timeout) => ExitCode::from(2),
        Ok(DoneStatus::MaxSteps) => ExitCode::from(2),
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(3)
        }
    }
}

fn run(cli: Cli) -> Result<DoneStatus> {
    let config = match &cli.config {
        Some(p) => Config::load(p).with_context(|| format!("loading {}", p.display()))?,
        None => Config::default(),
    };

    let c_bin = cli
        .c_bin
        .or(config.c_bin)
        .ok_or_else(|| anyhow!("--c-bin not set (neither CLI nor config)"))?;
    let rust_bin = cli
        .rust_bin
        .or(config.rust_bin)
        .ok_or_else(|| anyhow!("--rust-bin not set (neither CLI nor config)"))?;

    // Vector fields: config first, CLI appended.
    let c_args: Vec<String> = config.c_args.into_iter().chain(cli.c_arg).collect();
    let rust_args: Vec<String> = config.rust_args.into_iter().chain(cli.rust_arg).collect();

    let sync_points = merge_sync_points(config.sync_points, &cli.sync)?;

    let name_map = merge_name_map(config.name_map, &cli.name_map)?;

    let trace_entry = match (cli.entry.as_deref(), config.entry) {
        (Some(s), _) => Some(parse_entry(s)?),
        (None, Some(e)) => Some(entry_spec(e)),
        (None, None) => None,
    };

    let skip_c_funcs: Vec<String> = config
        .skip_c_funcs
        .into_iter()
        .chain(cli.skip_c_func)
        .collect();
    let skip_rust_funcs: Vec<String> = config
        .skip_rust_funcs
        .into_iter()
        .chain(cli.skip_rust_func)
        .collect();
    let skip_c_files: Vec<String> = config
        .skip_c_files
        .into_iter()
        .chain(cli.skip_c_file)
        .collect();
    let skip_rust_files: Vec<String> = config
        .skip_rust_files
        .into_iter()
        .chain(cli.skip_rust_file)
        .collect();

    let trace_mode = cli.trace || config.trace;
    if trace_mode && trace_entry.is_none() && sync_points.is_empty() {
        bail!("trace mode requires either --entry / [entry] or at least one --sync / [[sync]]");
    }

    let timeout = cli.timeout.or(config.timeout).unwrap_or(30);
    let max_steps = cli.max_steps.or(config.max_steps).unwrap_or(10_000);
    let reorder_window = cli.reorder_window.or(config.reorder_window).unwrap_or(0);

    let opts = CompareOptions {
        sync_points,
        name_map,
        timeout: Duration::from_secs(timeout),
        max_steps,
        trace_mode,
        reorder_window,
        skip_c_funcs,
        skip_rust_funcs,
        skip_c_files,
        skip_rust_files,
        trace_entry,
    };

    let c = Driver::spawn("c", &c_bin, &c_args).context("spawn C gdb")?;
    let rust = Driver::spawn("rust", &rust_bin, &rust_args).context("spawn Rust gdb")?;

    let final_status = Arc::new(Mutex::new(None::<DoneStatus>));
    let fs = final_status.clone();
    let stdout = std::io::stdout();

    let mut cmp = Comparator::new(c, rust, opts);
    let status = cmp.run(Box::new(move |e: &Event| {
        let mut out = stdout.lock();
        if let Ok(s) = serde_json::to_string(e) {
            let _ = writeln!(out, "{s}");
            let _ = out.flush();
        }
        if let Event::Done { status, .. } = e {
            *fs.lock().unwrap() = Some(*status);
        }
    }))?;

    cmp.quit().ok();

    let captured = *final_status.lock().unwrap();
    Ok(captured.unwrap_or(status))
}

fn merge_sync_points(cfg: Vec<SyncSpec>, cli: &[String]) -> Result<Vec<SyncPoint>> {
    let mut out: Vec<SyncPoint> = cfg
        .into_iter()
        .map(|s| SyncPoint {
            c_loc: s.c,
            rust_loc: s.rust,
            c_condition: s.when_c,
            rust_condition: s.when_rust,
            compare_return: s.compare_return,
            arg_map: s.arg_map,
            watch_map: s.watch_map,
            watch_callbacks: Vec::new(),
        })
        .collect();
    for s in cli {
        out.push(parse_sync_point(s)?);
    }
    Ok(out)
}

fn parse_sync_point(s: &str) -> Result<SyncPoint> {
    let (body, return_flag) = match s.rsplit_once(':') {
        Some((b, "return")) => (b, true),
        _ => (s, false),
    };
    let (c, r) = body
        .split_once('=')
        .ok_or_else(|| anyhow!("--sync {s:?}: expected C=RUST[:return]"))?;
    if c.is_empty() || r.is_empty() {
        bail!("--sync {s:?}: empty side");
    }
    Ok(SyncPoint {
        c_loc: c.to_string(),
        rust_loc: r.to_string(),
        c_condition: None,
        rust_condition: None,
        compare_return: return_flag,
        arg_map: Vec::new(),
        watch_map: Vec::new(),
        watch_callbacks: Vec::new(),
    })
}

fn parse_entry(s: &str) -> Result<TraceEntry> {
    let (c, r) = s
        .split_once('=')
        .ok_or_else(|| anyhow!("--entry {s:?}: expected C=RUST"))?;
    Ok(TraceEntry {
        c_loc: c.to_string(),
        rust_loc: r.to_string(),
    })
}

fn entry_spec(e: EntrySpec) -> TraceEntry {
    TraceEntry {
        c_loc: e.c,
        rust_loc: e.rust,
    }
}

fn merge_name_map(cfg: Vec<NameMapSpec>, cli: &[String]) -> Result<NameMap> {
    let mut pairs = Vec::new();
    for m in cfg {
        let cr =
            Regex::new(&m.c).with_context(|| format!("bad C regex in [[name_map]]: {:?}", m.c))?;
        let rr = Regex::new(&m.rust)
            .with_context(|| format!("bad Rust regex in [[name_map]]: {:?}", m.rust))?;
        pairs.push((cr, rr));
    }
    for s in cli {
        let (c, r) = s
            .split_once('=')
            .ok_or_else(|| anyhow!("--name-map {s:?}: expected C_RE=RUST_RE"))?;
        let cr = Regex::new(c).with_context(|| format!("bad C regex in --name-map {s:?}"))?;
        let rr = Regex::new(r).with_context(|| format!("bad Rust regex in --name-map {s:?}"))?;
        pairs.push((cr, rr));
    }
    Ok(NameMap { pairs })
}
