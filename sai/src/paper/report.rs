use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};

use chrono::{NaiveDate, Utc};
use clap::{Args, ValueEnum};
use sai_core::{
    errors::{Code, SaiError},
    paper::{
        engine::PriceWrite,
        report::{self, Interval, PriceTape, Report, Window},
        state::{PaperBook, Run, fold},
    },
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::PaperCtx;

#[derive(Args)]
pub(crate) struct WindowArgs {
    /// Include events at or after this RFC 3339 timestamp or UTC date.
    #[arg(long)]
    pub since: Option<String>,
    /// Include events through this RFC 3339 timestamp or UTC date.
    #[arg(long)]
    pub until: Option<String>,
}

impl WindowArgs {
    pub(crate) fn parse(&self) -> Result<Window, SaiError> {
        self.parse_as("--")
    }

    /// Parse the bounds. Errors put `prefix` before their names.
    pub(crate) fn parse_as(&self, prefix: &str) -> Result<Window, SaiError> {
        Window::parse(self.since.as_deref(), self.until.as_deref())
            .map_err(|error| invalid(error.message(prefix)))
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum GroupBy {
    Market,
    Day,
    Position,
}

impl From<GroupBy> for report::GroupBy {
    fn from(group: GroupBy) -> Self {
        match group {
            GroupBy::Market => Self::Market,
            GroupBy::Day => Self::Day,
            GroupBy::Position => Self::Position,
        }
    }
}

#[derive(Args)]
pub(crate) struct PnlArgs {
    #[arg(long)]
    pub by: Option<GroupBy>,
    #[command(flatten)]
    pub window: WindowArgs,
}

#[derive(Args)]
pub(crate) struct EquityArgs {
    /// Sample at the end of each UTC hour or day. Defaults to 1d.
    #[arg(long, value_parser = ["1h", "1d"])]
    pub interval: Option<String>,
    #[command(flatten)]
    pub window: WindowArgs,
}

#[derive(Args)]
pub(crate) struct CompareArgs {
    #[arg(required = true, num_args = 2..)]
    pub runs: Vec<String>,
    #[command(flatten)]
    pub window: WindowArgs,
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum ExportFormat {
    Jsonl,
    Csv,
}

impl ExportFormat {
    fn extension(self) -> &'static str {
        match self {
            Self::Jsonl => "jsonl",
            Self::Csv => "csv",
        }
    }
}

#[derive(Args)]
pub(crate) struct ExportArgs {
    #[arg(long, value_enum, default_value = "jsonl")]
    pub format: ExportFormat,
    /// Output directory. Defaults to a fresh directory under the paper data directory.
    #[arg(long)]
    pub out: Option<PathBuf>,
    #[command(flatten)]
    pub window: WindowArgs,
}

pub(crate) fn pnl(ctx: &PaperCtx, args: PnlArgs) -> Result<Value, SaiError> {
    current_report(ctx, args.window, true, |run| {
        Ok(run.pnl(args.by.map(Into::into)))
    })
}

pub(crate) fn equity(ctx: &PaperCtx, args: EquityArgs) -> Result<Value, SaiError> {
    let interval = match args.interval.as_deref() {
        Some("1h") => Interval::Hour,
        Some("1d") | None => Interval::Day,
        _ => return Err(invalid("Equity interval must be 1h or 1d")),
    };
    current_report(ctx, args.window, true, |run| {
        Ok(
            json!({"interval": args.interval.as_deref().unwrap_or("1d"), "equity": run.equity(interval)}),
        )
    })
}

pub(crate) fn stats(ctx: &PaperCtx, args: WindowArgs) -> Result<Value, SaiError> {
    current_report(ctx, args, true, |run| Ok(run.stats()))
}

pub(crate) fn compare(ctx: &PaperCtx, args: CompareArgs) -> Result<Value, SaiError> {
    let window = args.window.parse()?;
    let events = ctx.read_events()?;
    let book = fold(&events);
    let runs = args
        .runs
        .iter()
        .map(|id| select_run(ctx, &book, Some(id)))
        .collect::<Result<Vec<_>, _>>()?;
    let tape = load_prices(&ctx.paths.prices).map_err(price_error)?;
    let as_of = Utc::now();
    let reports = runs
        .into_iter()
        .map(|run| Report::new(&ctx.account, run, &events, &tape, window, as_of).map_err(invalid))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ctx.output(json!({"runs": report::compare_reports(&reports)})))
}

pub(crate) fn render_compare(value: &Value) {
    let Some(runs) = value["runs"].as_array() else {
        return;
    };
    println!("Paper runs for {}", value["account"].as_str().unwrap_or(""));
    let metrics = [
        ("Run", "/runId"),
        ("Starting capital (USD)", "/startingCapitalUsd"),
        ("Capital in (USD)", "/capitalInUsd"),
        ("Return (%)", "/returnPct"),
        ("Trades submitted", "/tradesSubmitted"),
        ("Fills", "/fills"),
        ("Non-fills", "/nonFills"),
        ("Closed positions", "/closedPositions"),
        ("Max drawdown (USD)", "/maxDrawdownUsd"),
        ("Max drawdown (%)", "/maxDrawdownPct"),
        ("Win rate (%)", "/winRatePct"),
        ("Average win (USD)", "/averageWinUsd"),
        ("Average loss (USD)", "/averageLossUsd"),
        ("Average hold (s)", "/holdTime/averageSeconds"),
        ("Median hold (s)", "/holdTime/medianSeconds"),
        ("Holds < 1m", "/holdTime/distribution/0/count"),
        ("Holds 1m to < 1h", "/holdTime/distribution/1/count"),
        ("Holds 1h to < 1d", "/holdTime/distribution/2/count"),
        ("Holds >= 1d", "/holdTime/distribution/3/count"),
        ("Fees (USD)", "/feesUsd"),
        ("Liquidations", "/liquidations"),
        ("Fill slippage (USD)", "/fillSlippageUsd"),
    ];
    let columns: Vec<Vec<String>> = runs
        .iter()
        .map(|run| {
            metrics
                .iter()
                .map(|(_, key)| match run.pointer(key) {
                    Some(Value::String(text)) => text.clone(),
                    Some(Value::Number(number)) if number.is_f64() => {
                        format!("{:.4}", number.as_f64().expect("number"))
                    }
                    Some(Value::Number(number)) => number.to_string(),
                    _ => String::from("n/a"),
                })
                .collect()
        })
        .collect();
    let widths: Vec<_> = columns
        .iter()
        .map(|column| column.iter().map(|cell| cell.len()).max().unwrap_or(0))
        .collect();
    for (index, (label, _)) in metrics.iter().enumerate() {
        print!("{label:24}");
        for (column, width) in columns.iter().zip(&widths) {
            print!("  {:>width$}", column[index]);
        }
        println!();
    }
}

pub(crate) fn export(ctx: &PaperCtx, args: ExportArgs) -> Result<Value, SaiError> {
    current_report(ctx, args.window, true, |run| {
        let data = run.export();
        let default_dir = if args.out.is_none() {
            let root = ctx.paths.root.join("exports");
            fs::create_dir_all(&root).map_err(export_error)?;
            let dir = tempfile::Builder::new()
                .prefix("run-")
                .tempdir_in(root)
                .map_err(export_error)?;
            Some(dir)
        } else {
            None
        };
        let dir = args
            .out
            .as_deref()
            .or(default_dir.as_ref().map(|dir| dir.path()))
            .expect("explicit or default export directory");
        let files = write_exports(dir, args.format, data).map_err(export_error)?;
        if let Some(dir) = default_dir {
            let _ = dir.keep();
        }
        Ok(json!({"format": args.format.extension(), "files": files}))
    })
}

pub(crate) fn verify(ctx: &PaperCtx, args: WindowArgs) -> Result<Value, SaiError> {
    current_report(ctx, args, false, |run| Ok(run.verify()))
}

fn current_report(
    ctx: &PaperCtx,
    args: WindowArgs,
    mark: bool,
    command: impl FnOnce(&Report<'_>) -> Result<Value, SaiError>,
) -> Result<Value, SaiError> {
    let window = args.parse()?;
    let events = ctx.read_events()?;
    let book = fold(&events);
    let run = select_run(ctx, &book, None)?;
    let tape = if mark {
        load_prices(&ctx.paths.prices).map_err(price_error)?
    } else {
        PriceTape::default()
    };
    let report =
        Report::new(&ctx.account, run, &events, &tape, window, Utc::now()).map_err(invalid)?;
    let mut value = command(&report)?;
    value["runId"] = json!(run.id);
    Ok(ctx.output(value))
}

fn select_run<'a>(
    ctx: &PaperCtx,
    book: &'a PaperBook,
    id: Option<&str>,
) -> Result<&'a Run, SaiError> {
    match id {
        Some(id) => book
            .accounts
            .get(&ctx.account)
            .and_then(|account| account.runs.get(id))
            .ok_or_else(|| {
                invalid(format!(
                    "Unknown paper run {id:?} for account {}",
                    ctx.account
                ))
            }),
        None => book
            .current_run(&ctx.account)
            .ok_or_else(|| invalid("No current paper run. Start one with `sai paper init`.")),
    }
}

fn load_prices(dir: &Path) -> io::Result<PriceTape> {
    #[derive(Deserialize)]
    struct StoredPrice {
        #[serde(alias = "symbol")]
        market: String,
        price: f64,
        block: u64,
        #[serde(alias = "seenAt")]
        ts: String,
    }

    let entries = match fs::read_dir(dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(PriceTape::default());
        }
        result => result?,
    };
    let mut files: Vec<_> = entries
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<_>>()?;
    files.sort();
    let mut writes = Vec::<PriceWrite>::new();
    for path in files.into_iter().filter(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".jsonl"))
            .is_some_and(|day| day.parse::<NaiveDate>().is_ok())
    }) {
        let mut reader = BufReader::new(File::open(&path)?);
        let mut line = Vec::new();
        for index in 1.. {
            line.clear();
            reader.read_until(b'\n', &mut line)?;
            // A write without a newline may still be in flight.
            if !line.ends_with(b"\n") {
                break;
            }
            match serde_json::from_slice::<StoredPrice>(&line) {
                Ok(write) => writes.push(PriceWrite {
                    market: write.market,
                    price: write.price,
                    block: write.block,
                    ts: write.ts,
                    oracle_time_unknown: true,
                }),
                Err(err) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("{}:{index}: {err}", path.display()),
                    ));
                }
            }
        }
    }
    PriceTape::new(writes).map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))
}

fn write_exports(dir: &Path, format: ExportFormat, data: report::Export) -> io::Result<Value> {
    fs::create_dir_all(dir)?;
    let context = &["v", "ts", "account", "runId", "origin", "kind"];
    let tables = [
        ("journal", data.journal, &context[..]),
        (
            "fills",
            data.fills,
            &[
                "ts",
                "account",
                "runId",
                "orderId",
                "positionId",
                "market",
                "side",
                "referencePrice",
                "price",
                "block",
                "feeUsd",
                "fillSlippageUsd",
            ][..],
        ),
        (
            "closed-positions",
            data.closed_positions,
            &[
                "ts",
                "account",
                "runId",
                "kind",
                "orderId",
                "positionId",
                "market",
                "side",
                "closeType",
                "price",
                "block",
                "collateralUsd",
                "pnlUsd",
                "feeUsd",
                "openedAt",
                "entryPrice",
                "holdSeconds",
            ][..],
        ),
        (
            "equity",
            data.equity,
            &[
                "ts",
                "account",
                "runId",
                "equityUsd",
                "balanceUsd",
                "unrealizedPnlUsd",
                "unmarkedPositions",
            ][..],
        ),
    ];
    let mut pending = Vec::new();
    for (name, rows, columns) in tables {
        let path = dir.join(format!("{name}.{}", format.extension()));
        let mut file = sai_core::files::private_tempfile(dir, ".paper-export-")?;
        let mut writer = BufWriter::new(file.as_file_mut());
        match format {
            ExportFormat::Jsonl => {
                for row in &rows {
                    serde_json::to_writer(&mut writer, row)?;
                    writer.write_all(b"\n")?;
                }
            }
            ExportFormat::Csv => write_csv(&mut writer, &rows, columns)?,
        }
        writer.flush()?;
        drop(writer);
        pending.push((path, file, rows.len()));
    }
    let mut files = Vec::new();
    for (path, file, rows) in pending {
        if let Err(error) = file.persist_noclobber(&path) {
            for (created, _) in files {
                let _ = fs::remove_file(created);
            }
            return Err(io::Error::new(
                error.error.kind(),
                format!("{}: {}", path.display(), error.error),
            ));
        }
        files.push((path, rows));
    }
    Ok(json!(
        files
            .into_iter()
            .map(|(path, rows)| json!({"path": path, "rows": rows}))
            .collect::<Vec<_>>()
    ))
}

fn write_csv(mut writer: impl Write, rows: &[Value], initial: &[&str]) -> io::Result<()> {
    let mut columns = initial.to_vec();
    let mut seen: BTreeSet<_> = initial.iter().copied().collect();
    for row in rows {
        for key in row.as_object().expect("export row object").keys() {
            if seen.insert(key) {
                columns.push(key);
            }
        }
    }
    csv_row(&mut writer, columns.iter().copied())?;
    for row in rows {
        let cells = columns.iter().map(|column| match &row[*column] {
            Value::Null => String::new(),
            Value::String(text)
                if *column == "reason"
                    && (text.starts_with(['\t', '\r', '\n'])
                        || text
                            .trim_start()
                            .starts_with(['=', '+', '-', '@', '＝', '＋', '－', '＠'])) =>
            {
                format!("'{text}")
            }
            Value::String(text) => text.clone(),
            value => value.to_string(),
        });
        csv_row(&mut writer, cells)?;
    }
    Ok(())
}

fn csv_row(
    mut writer: impl Write,
    cells: impl IntoIterator<Item = impl AsRef<str>>,
) -> io::Result<()> {
    for (index, cell) in cells.into_iter().enumerate() {
        if index != 0 {
            writer.write_all(b",")?;
        }
        let cell = cell.as_ref();
        if cell.contains([',', '"', '\r', '\n']) {
            write!(writer, "\"{}\"", cell.replace('"', "\"\""))?;
        } else {
            writer.write_all(cell.as_bytes())?;
        }
    }
    writer.write_all(b"\r\n")
}

fn invalid(message: impl Into<String>) -> SaiError {
    SaiError::new(Code::InvalidRequest, message)
}

fn price_error(error: io::Error) -> SaiError {
    invalid(format!("Paper price tape: {error}"))
}

fn export_error(error: io::Error) -> SaiError {
    invalid(format!("Paper export: {error}"))
}

#[cfg(test)]
mod tests {
    use sai_core::settings::{Environment, Flags};

    use super::*;
    use crate::paper::{PaperCommand, run};

    #[test]
    fn report_selects_the_current_run_after_reset() {
        let home = tempfile::tempdir().unwrap();
        let env = Environment::new(home.path().to_owned(), |_| None);
        let args = || run::StartArgs {
            capital_usd: None,
            relay_delay_blocks: None,
        };
        let load =
            |command| PaperCtx::load(&env, &Flags::default(), Some("local"), &command).unwrap();
        let mut ctx = load(PaperCommand::Init(args()));
        let init = run::init(&mut ctx, args()).unwrap();
        let verify_args = || WindowArgs {
            since: None,
            until: None,
        };
        let report_ctx = load(PaperCommand::Verify(verify_args()));
        let reset = run::reset(&mut ctx, args()).unwrap();

        assert_eq!(report_ctx.run_id.as_deref(), init["runId"].as_str());
        assert_eq!(
            verify(&report_ctx, verify_args()).unwrap()["runId"],
            reset["runId"]
        );
    }
}
