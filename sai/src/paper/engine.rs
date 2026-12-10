use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Write},
    path::Path,
    time::Duration,
};

use clap::Subcommand;
use sai_core::{
    errors::{Code, SaiError},
    keeper::is_evm_address,
    paper::{engine as core, journal::PaperPaths},
};
use serde_json::{Value, json};

use super::{PaperCtx, emit};

#[derive(Subcommand)]
pub(crate) enum EngineCommand {
    #[command(hide = true)]
    Run,
    /// Start the engine in the background.
    Start,
    /// Stop the engine for this SAI_HOME.
    Stop,
    /// Show the engine lock and last heartbeat.
    Status,
    /// Read the engine log.
    Logs {
        /// Print new log lines until interrupted.
        #[arg(long)]
        follow: bool,
    },
}

#[derive(Subcommand)]
pub(crate) enum TapeCommand {
    /// Record oracle writes in the foreground until interrupted.
    Record {
        /// Market symbols or IDs. The default is every market.
        #[arg(value_name = "MARKETS", value_delimiter = ',')]
        markets: Vec<String>,
    },
    /// List recorded days, markets, and write counts.
    List,
}

pub(crate) fn dispatch_engine(
    ctx: &PaperCtx,
    args: EngineCommand,
    json: bool,
) -> Result<(), SaiError> {
    if matches!(args, EngineCommand::Logs { follow: true }) {
        return runtime()?.block_on(follow_logs(ctx, json));
    }
    let value = engine(ctx, args)?;
    emit(ctx.output(value), json, render_engine)
}

pub(crate) fn dispatch_tape(ctx: &PaperCtx, args: TapeCommand, json: bool) -> Result<(), SaiError> {
    let value = tape(ctx, args)?;
    emit(ctx.output(value), json, render_tape)
}

pub(crate) fn engine(ctx: &PaperCtx, args: EngineCommand) -> Result<Value, SaiError> {
    match args {
        EngineCommand::Run => {
            let ran = foreground(ctx, None)?;
            if !ran {
                eprintln!("Paper engine already running in this SAI_HOME");
            }
            status(&ctx.paths)
        }
        EngineCommand::Start => {
            core::ensure_running(&ctx.paths, &ctx.settings)?;
            status(&ctx.paths)
        }
        EngineCommand::Stop => stop(&ctx.paths),
        EngineCommand::Status => status(&ctx.paths),
        EngineCommand::Logs { .. } => {
            let log = match fs::read_to_string(&ctx.paths.engine_log) {
                Ok(log) => log,
                Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
                Err(error) => return Err(core::engine_error(error)),
            };
            Ok(json!({"lines": log.lines().collect::<Vec<_>>()}))
        }
    }
}

pub(crate) fn tape(ctx: &PaperCtx, args: TapeCommand) -> Result<Value, SaiError> {
    match args {
        TapeCommand::Record { markets } => {
            if !foreground(ctx, Some(&markets))? {
                return Err(SaiError::new(
                    Code::InvalidRequest,
                    "Paper engine already running in this SAI_HOME. Run sai paper engine stop before recording in the foreground.",
                ));
            }
            Ok(json!({"recording": false}))
        }
        TapeCommand::List => {
            Ok(json!({"days": core::list_prices(&ctx.paths).map_err(core::engine_error)?}))
        }
    }
}

pub(crate) fn stop_cli(home: &Path, requested: Option<&str>, json: bool) -> Result<(), SaiError> {
    let account = match requested {
        None | Some("local") => "local".into(),
        Some(address) if is_evm_address(address) => address.to_ascii_lowercase(),
        Some(_) => {
            return Err(SaiError::usage(
                "Expected an EVM address or local for --as.",
            ));
        }
    };
    let mut value = stop(&PaperPaths::new(home))?;
    value["mode"] = json!("paper");
    value["account"] = json!(account);
    value["runId"] = Value::Null;
    emit(value, json, render_engine)
}

fn stop(paths: &PaperPaths) -> Result<Value, SaiError> {
    core::stop(paths).map_err(core::engine_error)?;
    status(paths)
}

pub(crate) fn status(paths: &PaperPaths) -> Result<Value, SaiError> {
    let running = core::is_running(paths).map_err(core::engine_error)?;
    let status = core::read_status(paths).map_err(core::engine_error)?;
    Ok(json!({"running": running, "status": status}))
}

fn render_engine(value: &Value) {
    if let Some(lines) = value["lines"].as_array() {
        for line in lines.iter().filter_map(Value::as_str) {
            println!("{line}");
        }
        return;
    }
    let state = if value["running"] == true {
        "running"
    } else {
        "stopped"
    };
    let status = &value["status"];
    println!("Paper engine {state}");
    if let Some(pid) = status["pid"].as_u64() {
        println!(
            "  PID {pid}  v{}",
            status["version"].as_str().unwrap_or_default()
        );
        println!(
            "  Started {}",
            status["startedAt"].as_str().unwrap_or_default()
        );
        println!(
            "  Heartbeat {}",
            status["heartbeatAt"].as_str().unwrap_or_default()
        );
        if let Some(block) = status["lastWriteBlock"].as_u64() {
            println!(
                "  Last oracle write {block} at {}",
                status["lastWriteAt"].as_str().unwrap_or_default()
            );
        }
        println!(
            "  Open orders {}  Open positions {}",
            status["openOrders"], status["openPositions"]
        );
        if let Some(markets) = status["marketsWatched"].as_array() {
            let names = markets.iter().filter_map(Value::as_str).collect::<Vec<_>>();
            println!("  Markets {}", names.join(", "));
        }
    }
}

fn render_tape(value: &Value) {
    let Some(days) = value["days"].as_array() else {
        println!("Paper tape recording stopped");
        return;
    };
    if days.is_empty() {
        println!("No paper oracle writes recorded");
    }
    for day in days {
        let markets = day["markets"]
            .as_object()
            .map(|counts| {
                counts
                    .iter()
                    .map(|(market, count)| format!("{market} {count}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        println!(
            "{}  {} writes  {}",
            day["day"].as_str().unwrap_or_default(),
            day["writes"],
            markets
        );
    }
}

fn foreground(ctx: &PaperCtx, recording: Option<&[String]>) -> Result<bool, SaiError> {
    runtime()?.block_on(core::run(&ctx.paths, &ctx.settings, recording, shutdown()))
}

fn runtime() -> Result<tokio::runtime::Runtime, SaiError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(core::engine_error)
}

async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

async fn follow_logs(ctx: &PaperCtx, json: bool) -> Result<(), SaiError> {
    let interrupt = shutdown();
    tokio::pin!(interrupt);
    let mut reader = None;
    let mut line = String::new();
    loop {
        if reader.is_none() {
            match File::open(&ctx.paths.engine_log) {
                Ok(file) => reader = Some(BufReader::new(file)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(core::engine_error(error)),
            }
        }
        if let Some(reader) = reader.as_mut() {
            while reader.read_line(&mut line).map_err(core::engine_error)? > 0 {
                if !line.ends_with('\n') {
                    break;
                }
                let text = line.trim_end_matches(['\r', '\n']);
                if json {
                    crate::local::emit(&ctx.output(json!({"line": text})), true)?;
                } else if let Err(error) = writeln!(io::stdout().lock(), "{text}") {
                    if error.kind() == io::ErrorKind::BrokenPipe {
                        return Ok(());
                    }
                    return Err(core::engine_error(error));
                }
                line.clear();
            }
        }
        tokio::select! {
            () = &mut interrupt => return Ok(()),
            () = tokio::time::sleep(Duration::from_millis(200)) => {}
        }
    }
}
