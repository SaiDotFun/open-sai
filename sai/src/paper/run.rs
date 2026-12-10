use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, BufRead, BufReader},
    path::Path,
};

use chrono::{DateTime, FixedOffset, NaiveDate};
use clap::Args;
use sai_core::{
    errors::SaiError,
    files::open_regular,
    paper::{
        events::{Close, CloseType, Event, EventKind, NonFillReason, RunSource, Side},
        journal::update,
        state::{Run, fold},
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{PaperCtx, journal_error};

#[derive(Args)]
pub(crate) struct StartArgs {
    /// Starting paper capital in USD.
    #[arg(long, allow_negative_numbers = true)]
    pub capital_usd: Option<f64>,
    /// Simulated delay in oracle blocks.
    #[arg(long)]
    pub relay_delay_blocks: Option<u64>,
}

#[derive(Args)]
pub(crate) struct AmountArgs {
    /// USD amount.
    #[arg(allow_negative_numbers = true)]
    pub amount: f64,
}

pub(crate) fn init(ctx: &mut PaperCtx, args: StartArgs) -> Result<Value, SaiError> {
    start(ctx, args, RunSource::Init)
}

pub(crate) fn reset(ctx: &mut PaperCtx, args: StartArgs) -> Result<Value, SaiError> {
    start(ctx, args, RunSource::Reset)
}

fn start(ctx: &mut PaperCtx, args: StartArgs, source: RunSource) -> Result<Value, SaiError> {
    let paper = ctx.settings.paper();
    let capital_usd = args.capital_usd.unwrap_or(paper.capital_usd);
    let relay_delay_blocks = args.relay_delay_blocks.unwrap_or(paper.relay_delay_blocks);
    if !capital_usd.is_finite() || capital_usd < 0.0 {
        return Err(SaiError::usage(
            "Starting capital must be finite and nonnegative.",
        ));
    }
    let run_id = Uuid::new_v4().to_string();
    let (ended_run_id, closed_positions, cancelled_orders) = update(&ctx.paths, |history| {
        let book = fold(history);
        let mut events = Vec::new();
        let mut ended = (None, 0, 0);
        if let Some(run) = book.current_run(&ctx.account) {
            if source == RunSource::Init {
                return Err(invalid(
                    "An active paper run already exists. Use `sai paper reset` to start another.",
                ));
            }
            events = settle(ctx, run)?;
            ended = (Some(run.id.clone()), run.positions.len(), run.orders.len());
        }
        let event = |kind| Event::new(&ctx.account, &run_id, ctx.origin, kind);
        events.push(event(EventKind::RunStarted {
            capital_usd,
            relay_delay_blocks,
            source,
        }));
        events.push(event(EventKind::Command {
            name: if source == RunSource::Init {
                "init"
            } else {
                "reset"
            }
            .into(),
            args: json!({ "capitalUsd": capital_usd, "relayDelayBlocks": relay_delay_blocks }),
        }));
        Ok((events, ended))
    })
    .map_err(journal_error)?;
    ctx.run_id = Some(run_id);
    Ok(ctx.output(json!({
        "capitalUsd": capital_usd,
        "relayDelayBlocks": relay_delay_blocks,
        "endedRunId": ended_run_id,
        "closedPositions": closed_positions,
        "cancelledOrders": cancelled_orders,
    })))
}

fn settle(ctx: &PaperCtx, run: &Run) -> io::Result<Vec<Event>> {
    let markets = run
        .positions
        .values()
        .map(|p| p.order.market.as_str())
        .collect();
    let marks = latest_writes(&ctx.paths.prices, &markets)?;
    let event = |kind| Event::new(&ctx.account, &run.id, ctx.origin, kind);
    let mut events = Vec::new();
    for position in run.positions.values() {
        let (price, block) = marks
            .get(position.order.market.as_str())
            .filter(|write| write.block >= position.opened_block)
            .map_or((position.entry_price, position.opened_block), |write| {
                (write.price, write.block)
            });
        let order = &position.order;
        let direction = match order.side {
            Side::Long => 1.0,
            Side::Short => -1.0,
        };
        let pnl_usd = (price - position.entry_price) / position.entry_price
            * order.collateral_usd
            * order.leverage
            * direction;
        if !pnl_usd.is_finite() {
            return Err(invalid(format!(
                "Cannot settle paper position {}: PnL is not finite.",
                position.id
            )));
        }
        if let Some(request) = run.pending_closes.get(&position.id) {
            let mut cancelled = event(EventKind::CloseNotFilled {
                position_id: position.id.clone(),
                reason: NonFillReason::Cancelled,
                block,
            });
            cancelled.intent = Some(request.intent.clone());
            events.push(cancelled);
        }
        events.push(event(EventKind::PositionClosed(Close {
            position_id: position.id.clone(),
            price,
            block,
            close_type: CloseType::User,
            collateral_usd: order.collateral_usd,
            pnl_usd,
            fee_usd: 0.0,
        })));
    }
    events.extend(run.orders.keys().map(|order_id| {
        event(EventKind::OrderCancelled {
            order_id: order_id.clone(),
        })
    }));
    events.push(event(EventKind::RunEnded));
    Ok(events)
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TapeWrite {
    token: u64,
    symbol: String,
    price: f64,
    block: u64,
    block_ts: Option<DateTime<FixedOffset>>,
    seen_at: DateTime<FixedOffset>,
}

impl TapeWrite {
    fn at_least_as_recent_as(&self, previous: &Self) -> bool {
        self.block
            .cmp(&previous.block)
            .then_with(|| match (self.block_ts, previous.block_ts) {
                (Some(current), Some(previous)) => current.cmp(&previous),
                _ => self.seen_at.cmp(&previous.seen_at),
            })
            .is_ge()
    }
}

pub(super) fn latest_market_mark(
    ctx: &PaperCtx,
    market: &str,
) -> Result<Option<(f64, u64)>, SaiError> {
    let marks =
        latest_writes(&ctx.paths.prices, &BTreeSet::from([market])).map_err(journal_error)?;
    Ok(marks.get(market).map(|write| (write.price, write.block)))
}

fn latest_writes<'a>(
    prices: &Path,
    markets: &BTreeSet<&'a str>,
) -> io::Result<BTreeMap<&'a str, TapeWrite>> {
    let mut latest = BTreeMap::<&str, TapeWrite>::new();
    if markets.is_empty() {
        return Ok(latest);
    }
    let entries = match fs::read_dir(prices) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(latest);
        }
        Err(error) => return Err(error),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(day) = name
            .to_str()
            .and_then(|name| name.strip_suffix(".jsonl"))
            .and_then(|date| date.parse::<NaiveDate>().ok())
        else {
            continue;
        };
        files.push((day, entry.path()));
    }
    files.sort_unstable();
    for (_, path) in files {
        let mut reader = BufReader::new(open_regular(&path)?);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line)? != 0 && line.ends_with(b"\n") {
            let write: TapeWrite = serde_json::from_slice(&line).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: {error}", path.display()),
                )
            })?;
            line.clear();
            if !write.price.is_finite() || write.price <= 0.0 {
                continue;
            }
            for &market in markets {
                if (write.symbol.eq_ignore_ascii_case(market) || market.parse() == Ok(write.token))
                    && latest
                        .get(market)
                        .is_none_or(|last| write.at_least_as_recent_as(last))
                {
                    latest.insert(market, write.clone());
                }
            }
        }
    }
    Ok(latest)
}

pub(crate) fn fund(ctx: &PaperCtx, args: AmountArgs) -> Result<Value, SaiError> {
    change_cash(ctx, args.amount, false)
}

pub(crate) fn withdraw(ctx: &PaperCtx, args: AmountArgs) -> Result<Value, SaiError> {
    change_cash(ctx, args.amount, true)
}

fn change_cash(ctx: &PaperCtx, amount_usd: f64, withdraw: bool) -> Result<Value, SaiError> {
    if !amount_usd.is_finite() || amount_usd <= 0.0 {
        return Err(SaiError::usage(
            "Amount must be finite and greater than zero.",
        ));
    }
    update(&ctx.paths, |history| {
        let book = fold(history);
        let run = book.current_run(&ctx.account)
            .ok_or_else(|| invalid("No active paper run. Use `sai paper init` first."))?;
        let (balance, available) = run.cash_after(if withdraw { -amount_usd } else { amount_usd });
        let (name, kind) = if withdraw {
            if available.is_sign_negative() {
                return Err(invalid(format!(
                    "Cannot withdraw {amount_usd} USD. Available cash is {} USD after reserving margin.",
                    run.available_usd().max(0.0),
                )));
            }
            ("withdraw", EventKind::Withdrawn { amount_usd })
        } else {
            ("fund", EventKind::Funded { amount_usd })
        };
        if !balance.is_finite() {
            return Err(invalid("Resulting paper balance must be finite."));
        }
        let event = |kind| Event::new(&ctx.account, &run.id, ctx.origin, kind);
        let events = vec![
            event(kind),
            event(EventKind::Command {
                name: name.into(),
                args: json!({"amountUsd": amount_usd}),
            }),
        ];
        let result = ctx.output(json!({
            "runId": run.id,
            "amountUsd": amount_usd,
            "balanceUsd": balance,
            "availableUsd": available,
            "marginInUseUsd": run.margin_in_use_usd(),
        }));
        Ok((events, result))
    }).map_err(journal_error)
}

pub(crate) fn runs(ctx: &PaperCtx) -> Result<Value, SaiError> {
    let book = fold(&ctx.read_events()?);
    let mut runs: Vec<_> = book
        .accounts
        .get(&ctx.account)
        .into_iter()
        .flat_map(|account| account.runs.values())
        .collect();
    runs.sort_by(|a, b| (&a.started_at, &a.id).cmp(&(&b.started_at, &b.id)));
    let rows: Vec<_> = runs
        .iter()
        .map(|run| {
            json!({
                "runId": run.id,
                "source": run.source,
                "capitalUsd": run.starting_capital_usd,
                "relayDelayBlocks": run.relay_delay_blocks,
                "startedAt": run.started_at,
                "endedAt": run.ended_at,
                "balanceUsd": run.balance_usd,
            })
        })
        .collect();
    Ok(ctx.output(json!({
        "runId": book.current_run(&ctx.account).map(|run| &run.id),
        "runs": rows,
    })))
}

pub(crate) fn render_start(value: &Value) {
    if let Some(ended) = value["endedRunId"].as_str() {
        println!(
            "Ended paper run {ended}. Closed {} positions and cancelled {} orders.",
            value["closedPositions"], value["cancelledOrders"],
        );
    }
    println!(
        "Started paper run {} for {} with {} USD and a {}-block relay delay.",
        value["runId"].as_str().unwrap_or_default(),
        value["account"].as_str().unwrap_or_default(),
        value["capitalUsd"],
        value["relayDelayBlocks"],
    );
}

pub(crate) fn render_cash(value: &Value) {
    println!(
        "Paper balance: {} USD ({} USD available).",
        value["balanceUsd"], value["availableUsd"]
    );
}

pub(crate) fn render_runs(value: &Value) {
    let rows = value["runs"].as_array().expect("paper runs array");
    if rows.is_empty() {
        println!(
            "No paper runs for {}.",
            value["account"].as_str().unwrap_or_default()
        );
    }
    for run in rows {
        println!(
            "{}  {}  {} USD",
            run["runId"].as_str().unwrap_or_default(),
            if run["endedAt"].is_null() {
                "active"
            } else {
                "ended"
            },
            run["balanceUsd"],
        );
    }
}

pub(super) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
