use std::{
    collections::HashMap,
    thread,
    time::{Duration, Instant},
};

use clap::Subcommand;
use sai_core::{
    errors::{Code, ExitCode, SaiError},
    keeper::canonical_account,
    paper::{
        events::{Close, Event, EventKind, NonFillReason, Side},
        state::{Position, fold},
    },
    wait::{self, Outcome},
};
use serde_json::{Value, json};

use super::{PaperCtx, emit};

#[derive(Subcommand)]
pub(crate) enum IntentCommand {
    /// List paper intents for an account.
    Local { addr: Option<String> },
    /// Show journal outcomes for an account or intent key.
    #[command(args_override_self = true)]
    Status {
        addr: Option<String>,
        #[arg(long)]
        key: Option<String>,
    },
    /// Wait for a paper intent's final outcome.
    Wait {
        #[arg(value_name = "KEY")]
        identity: String,
        #[arg(long, conflicts_with = "key")]
        addr: Option<String>,
        #[arg(long)]
        key: Option<String>,
        #[arg(long, default_value_t = wait::DEFAULT_TIMEOUT.to_string(), allow_hyphen_values = true)]
        timeout: String,
    },
}

pub(super) fn journal_address(addr: &str) -> Result<String, SaiError> {
    if addr == "local" {
        return Ok(addr.into());
    }
    canonical_account(addr).ok_or_else(|| {
        SaiError::usage("Expected an EVM or Nibiru address or local for paper intent lookup.")
    })
}

pub(crate) fn run(ctx: &PaperCtx, args: IntentCommand) -> Result<Value, SaiError> {
    let (addr, key, timeout) = match &args {
        IntentCommand::Local { addr } => (addr.as_deref(), None, None),
        IntentCommand::Status { addr, key } => (addr.as_deref(), key.as_deref(), None),
        IntentCommand::Wait {
            identity,
            addr,
            key,
            timeout,
        } => {
            let seconds = timeout.trim().parse().map_err(|_| {
                SaiError::usage("Invalid value for '--timeout': expected a number of seconds.")
            })?;
            let (addr, key) = match key {
                Some(key) => (Some(identity.as_str()), key.as_str()),
                None => (addr.as_deref(), identity.as_str()),
            };
            (addr, Some(key), Some(wait::validate_timeout(seconds)?))
        }
    };
    let events = ctx.read_events()?;
    let account = match addr {
        Some(addr) => journal_address(addr)?,
        None => ctx.account.clone(),
    };
    let book = fold(&events);
    let run_id = book.current_run(&account).map(|run| run.id.as_str());
    let scope =
        (key.is_none() || addr.is_some() || ctx.account_explicit).then_some(account.as_str());
    if let (Some(key), Some(timeout)) = (key, timeout) {
        return wait_for(ctx, scope, run_id, key, timeout);
    }

    let records = records(&events, scope, run_id, key);
    let mut output = match args {
        IntentCommand::Local { .. } => {
            let rows: Vec<_> = records
                .iter()
                .map(|record| {
                    json!({
                        "intentKey": record.key,
                        "kind": record.kind(),
                        "status": record.local_status(),
                    })
                })
                .collect();
            ctx.output(json!(rows))
        }
        IntentCommand::Status { .. } => {
            let rows: Vec<_> = records.iter().map(Record::status_row).collect();
            let mut output = ctx.output(json!({"userIntents": rows}));
            if let (Some(_), Some(record)) = (key, records.first()) {
                let outcome = match record.outcome() {
                    Outcome::Unknown => "pending",
                    Outcome::Failed | Outcome::Rejected | Outcome::Liquidated => "terminal-failed",
                    _ => "terminal-filled",
                };
                output["outcome"] = json!(outcome);
                output["localStatus"] = json!(record.local_status());
                output["matchedTradeHistory"] =
                    json!(record.history().into_iter().collect::<Vec<_>>());
            }
            output
        }
        IntentCommand::Wait { .. } => {
            unreachable!("wait was handled before reading status")
        }
    };
    output["account"] = json!(
        records
            .first()
            .map_or(account.as_str(), |record| &record.event.account)
    );
    output["runId"] = json!(
        records
            .first()
            .map_or(run_id, |record| Some(record.event.run_id.as_str()))
    );
    Ok(output)
}

pub(super) fn wait_for(
    ctx: &PaperCtx,
    account: Option<&str>,
    run_id: Option<&str>,
    key: &str,
    timeout: Duration,
) -> Result<Value, SaiError> {
    let started = Instant::now();
    loop {
        let events = ctx.read_events()?;
        let records = records(&events, account, run_id, Some(key));
        let record = records.first();
        let owner = record.map_or(account.unwrap_or(&ctx.account), |record| {
            &record.event.account
        });
        let left = timeout.saturating_sub(started.elapsed());
        if let Some(record) = record.filter(|record| record.outcome() != Outcome::Unknown) {
            return Ok(decorate(
                ctx,
                owner,
                Some(&record.event.run_id),
                record.receipt(&events),
            ));
        }
        if left.is_zero() {
            let mut receipt = wait::unknown_result(key).body;
            receipt["addr"] = json!(owner);
            receipt["message"] = json!("The paper intent outcome is still unknown.");
            receipt["hint"] = json!("Check this same paper intent again.");
            return Ok(decorate(
                ctx,
                owner,
                record.map_or(run_id, |record| Some(record.event.run_id.as_str())),
                receipt,
            ));
        }
        thread::sleep(left.min(Duration::from_millis(100)));
    }
}

fn decorate(ctx: &PaperCtx, account: &str, run_id: Option<&str>, value: Value) -> Value {
    let mut output = ctx.output(value);
    output["account"] = json!(account);
    output["runId"] = json!(run_id);
    output
}

pub(super) fn render(value: &Value) {
    println!("{value:#}");
}

pub(super) fn emit_outcome(
    mut value: Value,
    json: bool,
    render: impl FnOnce(&Value),
) -> Result<ExitCode, SaiError> {
    let mut exit = ExitCode::Ok;
    if let Some((code, error)) = outcome_error(&value) {
        exit = code.exit_code();
        if json {
            value["error"] = error;
        }
    }
    emit(value, json, render)?;
    Ok(exit)
}

pub(crate) fn outcome_error(value: &Value) -> Option<(Code, Value)> {
    let code = serde_json::from_value::<Code>(value["code"].clone()).ok()?;
    let mut error = json!({
        "code": code,
        "message": value["message"],
        "retryable": code.exit_code() == ExitCode::Rejected,
        "intentKey": value["intentKey"],
    });
    if let Some(hint) = value.get("hint") {
        error["hint"] = hint.clone();
    }
    Some((code, error))
}

struct Record<'a> {
    key: &'a str,
    event: &'a Event,
    terminal: Option<&'a Event>,
}

fn records<'a>(
    events: &'a [Event],
    account: Option<&str>,
    run_id: Option<&str>,
    key: Option<&str>,
) -> Vec<Record<'a>> {
    let mut records = Vec::<Record<'a>>::new();
    let mut indices = HashMap::<(&str, &str, &str), usize>::new();
    for event in events.iter().filter(|event| {
        account.is_none_or(|account| account == event.account)
            && (key.is_some() || Some(event.run_id.as_str()) == run_id)
    }) {
        let identity = |key| (event.account.as_str(), event.run_id.as_str(), key);
        if let Some(intent) = &event.intent
            && key.is_none_or(|key| key == intent.intent_key)
        {
            let intent_key = intent.intent_key.as_str();
            if let Some(&index) = indices.get(&identity(intent_key)) {
                records[index].terminal.get_or_insert(event);
            } else {
                let pending = matches!(event.kind, EventKind::CloseRequested { .. });
                if pending {
                    indices.insert(identity(intent_key), records.len());
                }
                records.push(Record {
                    key: intent_key,
                    event,
                    terminal: (!pending).then_some(event),
                });
            }
        }
        match &event.kind {
            EventKind::OrderPlaced(order) if key.is_none_or(|key| key == order.order_id) => {
                indices.insert(identity(order.order_id.as_str()), records.len());
                records.push(Record {
                    key: &order.order_id,
                    event,
                    terminal: None,
                });
            }
            EventKind::OrderFilled { order_id, .. }
            | EventKind::OrderNotFilled { order_id, .. }
            | EventKind::OrderCancelled { order_id }
            | EventKind::OrderRejected { order_id, .. } => {
                if let Some(&index) = indices.get(&identity(order_id.as_str())) {
                    records[index].terminal.get_or_insert(event);
                }
            }
            _ => {}
        }
    }
    records.reverse();
    records
}

impl Record<'_> {
    fn kind(&self) -> &'static str {
        match self.event.kind {
            EventKind::OrderPlaced(_) => "OPEN_TRADE",
            EventKind::OrderCancelled { .. } => "CANCEL_PENDING_TRADE",
            EventKind::PositionClosed(_) | EventKind::CloseRequested { percent: 100, .. } => {
                "CLOSE_POSITION"
            }
            EventKind::PositionPartiallyClosed(_) | EventKind::CloseRequested { .. } => {
                "DECREASE_POSITION_SIZE"
            }
            _ => "UPDATE_TRADE",
        }
    }

    fn outcome(&self) -> Outcome {
        match self.terminal.map(|event| &event.kind) {
            None => Outcome::Unknown,
            Some(
                EventKind::OrderFilled { .. }
                | EventKind::PositionClosed(_)
                | EventKind::PositionPartiallyClosed(_),
            ) => Outcome::Filled,
            Some(EventKind::OrderRejected { .. }) => Outcome::Rejected,
            Some(
                EventKind::OrderNotFilled {
                    reason: NonFillReason::Liquidated,
                    ..
                }
                | EventKind::CloseNotFilled {
                    reason: NonFillReason::Liquidated,
                    ..
                },
            ) => Outcome::Liquidated,
            Some(EventKind::OrderNotFilled { .. } | EventKind::CloseNotFilled { .. }) => {
                Outcome::Failed
            }
            Some(EventKind::OrderCancelled { .. }) if self.event.intent.is_none() => {
                Outcome::Failed
            }
            Some(_) => Outcome::Succeeded,
        }
    }

    fn local_status(&self) -> &'static str {
        match self.outcome() {
            Outcome::Unknown => "accepted",
            Outcome::Rejected => "rejected",
            _ => "terminal",
        }
    }

    fn execution_block(&self) -> Option<u64> {
        let event = self.terminal?;
        match &event.kind {
            EventKind::OrderFilled { block, .. } => Some(*block),
            EventKind::OrderNotFilled { block, .. } => *block,
            EventKind::CloseNotFilled { block, .. } => Some(*block),
            EventKind::TpslChanged { armed_block, .. } => Some(*armed_block),
            EventKind::PositionClosed(close) | EventKind::PositionPartiallyClosed(close) => {
                Some(close.block)
            }
            _ => event.intent.as_ref().map(|intent| intent.placed_block),
        }
    }

    fn status_row(&self) -> Value {
        let failed = matches!(
            self.outcome(),
            Outcome::Failed | Outcome::Rejected | Outcome::Liquidated
        );
        json!({
            "intentKey": self.key,
            "kind": self.kind(),
            "lifecycleStep": if failed { "exec_fail" } else if self.terminal.is_some() { "exec_pass" } else { "pending_exec" },
            "execActor": "server",
            "evmAddress": self.event.account,
            "nibiAddress": null,
            "txHash": null,
            "execBlock": self.execution_block(),
            "execBlockTs": self.terminal.map(|event| &event.ts),
            "errorCode": self.error_code(),
        })
    }

    fn error_code(&self) -> Option<&str> {
        match self.terminal.map(|event| &event.kind) {
            Some(
                EventKind::OrderNotFilled { reason, .. } | EventKind::CloseNotFilled { reason, .. },
            ) => Some(match reason {
                NonFillReason::Slippage => "slippage",
                NonFillReason::InvalidTpSl => "invalid_tp_sl",
                NonFillReason::Expired => "expired",
                NonFillReason::Liquidated => "liquidated",
                NonFillReason::Cancelled => "cancelled",
            }),
            Some(EventKind::OrderRejected { code, .. }) => Some(code),
            Some(EventKind::OrderCancelled { .. }) if self.event.intent.is_none() => {
                Some("cancelled")
            }
            _ => None,
        }
    }

    fn history(&self) -> Option<Value> {
        let event = self.terminal?;
        let (change, id) = match &event.kind {
            EventKind::OrderFilled { position_id, .. } => ("position_opened", position_id),
            EventKind::OrderCancelled { order_id } if self.event.intent.is_some() => {
                ("order_closed_user", order_id)
            }
            EventKind::PositionClosed(close) => ("position_closed_user", &close.position_id),
            EventKind::PositionPartiallyClosed(close) => {
                ("trade_size_decrease", &close.position_id)
            }
            EventKind::TpslChanged { position_id, .. } => ("tpsl_updated", position_id),
            EventKind::LeverageChanged { position_id, .. } => ("leverage_updated", position_id),
            EventKind::MarginChanged { position_id, .. } => ("leverage_updated", position_id),
            _ => return None,
        };
        Some(json!({
            "intentKey": self.key, "tradeChangeType": change, "txHash": null, "evmTxHash": null,
            "block": {"block": self.execution_block(), "block_ts": event.ts},
            "trade": {"id": id, "trader": event.account},
        }))
    }

    fn receipt(&self, events: &[Event]) -> Value {
        let event = self.terminal.expect("terminal intent");
        let outcome = self.outcome();
        let (order_type, request_block) = match &self.event.kind {
            EventKind::OrderPlaced(order) => (Some(order.order_type), Some(order.placed_block)),
            _ => (
                None,
                self.event.intent.as_ref().map(|intent| intent.placed_block),
            ),
        };
        let history = self.history().unwrap_or_default();
        let through_execution = events
            .split_inclusive(|entry| std::ptr::eq(entry, event))
            .next()
            .unwrap_or_default();
        let book = fold(through_execution);
        let run = book
            .accounts
            .get(&event.account)
            .and_then(|account| account.runs.get(&event.run_id));
        let position_id = history["trade"]["id"].as_str();
        let position = run.zip(position_id).and_then(|(run, id)| {
            run.positions.get(id).or_else(|| {
                run.closed_positions
                    .iter()
                    .rev()
                    .find(|closed| closed.position.id == id)
                    .map(|closed| &closed.position)
            })
        });
        let closed = match &event.kind {
            EventKind::PositionClosed(close) => Some(close),
            _ => None,
        };
        let position_now = position.map_or_else(
            || history["trade"].clone(),
            |position| {
                let mut escrow = None;
                let mut opening_fee = None;
                for entry in through_execution
                    .iter()
                    .filter(|entry| entry.account == event.account && entry.run_id == event.run_id)
                {
                    match &entry.kind {
                        EventKind::OrderPlaced(order)
                            if order.order_id == position.order.order_id =>
                        {
                            escrow = Some(order.collateral_usd);
                        }
                        EventKind::OrderFilled {
                            position_id,
                            fee_usd,
                            ..
                        } if position_id == &position.id => {
                            opening_fee = Some(*fee_usd);
                            break;
                        }
                        _ => {}
                    }
                }
                position_json(
                    position,
                    &event.account,
                    closed,
                    escrow.zip(opening_fee).map(|(escrow, fee)| escrow - fee),
                )
            },
        );
        let (mut fill, mut fees) = (Value::Null, Value::Null);
        match &event.kind {
            EventKind::OrderFilled { price, fee_usd, .. } => {
                let EventKind::OrderPlaced(order) = &self.event.kind else {
                    unreachable!()
                };
                let size = (order.collateral_usd - fee_usd) * order.leverage;
                fill = fill_json(*price, Some(size), Some(order.collateral_usd));
                fees = json!({"opening": fee_usd.to_string(), "closing": null, "borrowing": null});
            }
            EventKind::PositionClosed(close) | EventKind::PositionPartiallyClosed(close) => {
                let size = if closed.is_some() {
                    None
                } else {
                    position
                        .filter(|position| position.order.collateral_usd > 0.0)
                        .map(|position| {
                            let net_fraction =
                                1.0 - position.open_fee_usd / position.order.collateral_usd;
                            close.collateral_usd * net_fraction * position.order.leverage
                        })
                };
                fill = fill_json(close.price, size, None);
                fill["realizedPnl"] = closed.map_or(Value::Null, |close| {
                    json!({
                        "basis": "grossBeforeFees",
                        "collateralBaseUnits": (close.pnl_usd * 1_000_000.0).round() as i64,
                        "usd": close.pnl_usd.to_string(),
                        "percent": (close.pnl_usd / close.collateral_usd * 100.0).to_string(),
                    })
                });
                fees = json!({"opening": null, "closing": close.fee_usd.to_string(), "borrowing": null});
            }
            _ => {}
        }
        let execution = self.execution_block().map(|block| {
            json!({
                "source": "paper_journal",
                "block": block,
                "blockTs": event.ts,
                "historyId": null,
                "tradeChangeType": history["tradeChangeType"],
                "marketOrderSequence": null,
                "extraEffects": [],
            })
        });
        let mut output = json!({
            "intentKey": self.key, "addr": event.account, "outcome": outcome,
            "receipt": {
                "requestTxHash": null, "requestBlock": request_block,
                "action": {"kind": self.kind(), "orderType": order_type},
                "execution": execution, "fill": fill,
                "positionNow": position_now, "positionFeesUsd": fees,
            },
        });
        if let Some(reason) = self.error_code() {
            output["code"] = json!(outcome.code());
            output["keeperErrorCode"] = json!(reason);
            output["message"] = json!(format!("Paper intent did not fill: {reason}."));
        }
        output
    }
}

fn position_json(
    position: &Position,
    account: &str,
    close: Option<&Close>,
    open_collateral: Option<f64>,
) -> Value {
    let order = &position.order;
    let units = |usd: f64| (usd * 1_000_000.0).round() as i64;
    let collateral = units((order.collateral_usd - position.open_fee_usd).max(0.0));
    let open_collateral = open_collateral.map(units);
    let dollars = |units| (units as f64 / 1_000_000.0).to_string();
    json!({
        "id": position.id,
        "trader": account,
        "isOpen": close.is_none(),
        "isLong": order.side == Side::Long,
        "tradeType": "trade",
        "collateralAmount": collateral,
        "collateralUsd": dollars(collateral),
        "openCollateralAmount": open_collateral,
        "openCollateralUsd": open_collateral.map(dollars),
        "leverage": order.leverage,
        "openPrice": position.entry_price,
        "openBlock": {"block": position.opened_block},
        "closePrice": close.map(|close| close.price),
        "closeBlock": close.map(|close| json!({"block": close.block})),
        "tp": order.tp,
        "sl": order.sl,
        "perpBorrowing": {
            "marketId": order.market_id.or_else(|| order.market.parse().ok()),
            "collateralToken": {"symbol": "USDC"},
        },
    })
}

fn fill_json(price: f64, size: Option<f64>, escrow: Option<f64>) -> Value {
    json!({
        "price": price.to_string(),
        "sizeCollateralBaseUnits": size.map(|size| (size * 1_000_000.0).floor() as i64),
        "sizeCollateralUsd": size.map(|size| size.to_string()),
        "oraclePrice": price.to_string(),
        "escrowedCollateralBaseUnits": escrow.map(|usd| (usd * 1_000_000.0).round() as i64),
        "escrowedCollateralUsd": escrow.map(|usd| usd.to_string()),
    })
}
