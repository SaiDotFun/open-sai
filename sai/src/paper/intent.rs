use std::{
    collections::HashMap,
    thread,
    time::{Duration, Instant},
};

use clap::Subcommand;
use sai_core::{
    errors::{Code, ExitCode, SaiError},
    paper::{
        account::resolve,
        events::{Event, EventKind, NonFillReason},
        journal::read,
    },
    wait::{self, Outcome},
};
use serde_json::{Value, json};

use super::{PaperCtx, emit, journal_error};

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

pub(crate) fn run(
    ctx: &PaperCtx,
    args: IntentCommand,
) -> Result<Value, SaiError> {
    let (addr, key, timeout) = match &args {
        IntentCommand::Local { addr } => (addr.as_deref(), None, None),
        IntentCommand::Status { addr, key } => {
            (addr.as_deref(), key.as_deref(), None)
        }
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
    let events = read(&ctx.paths).map_err(journal_error)?;
    let account = match addr {
        Some(addr) => resolve(
            ctx.paths.root.parent().ok_or_else(SaiError::internal)?,
            Some(addr),
        )?,
        None => ctx.account.clone(),
    };
    let run_id = if account == ctx.account {
        ctx.run_id.as_deref()
    } else {
        active_run(&events, &account)
    };
    if let (Some(key), Some(timeout)) = (key, timeout) {
        return wait_for(ctx, &account, run_id, key, timeout);
    }

    let records = records(&events, &account, run_id, key);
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
                    Outcome::Failed
                    | Outcome::Rejected
                    | Outcome::Liquidated => "terminal-failed",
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
    output["account"] = json!(account);
    output["runId"] = json!(
        records
            .first()
            .map_or(run_id, |record| Some(record.event.run_id.as_str()))
    );
    Ok(output)
}

fn active_run<'a>(events: &'a [Event], account: &str) -> Option<&'a str> {
    events
        .iter()
        .rev()
        .filter(|event| event.account == account)
        .find_map(|event| match event.kind {
            EventKind::RunStarted { .. } => Some(Some(event.run_id.as_str())),
            EventKind::RunEnded => Some(None),
            _ => None,
        })
        .flatten()
}

pub(super) fn wait_for(
    ctx: &PaperCtx,
    account: &str,
    run_id: Option<&str>,
    key: &str,
    timeout: Duration,
) -> Result<Value, SaiError> {
    let started = Instant::now();
    loop {
        let events = read(&ctx.paths).map_err(journal_error)?;
        let records = records(&events, account, run_id, Some(key));
        let record = records.first();
        let left = timeout.saturating_sub(started.elapsed());
        if let Some(record) =
            record.filter(|record| record.outcome() != Outcome::Unknown)
        {
            return Ok(decorate(
                ctx,
                account,
                Some(&record.event.run_id),
                record.receipt(),
            ));
        }
        if left.is_zero() {
            let mut receipt = wait::unknown_result(key).body;
            receipt["addr"] = json!(account);
            receipt["message"] =
                json!("The paper intent outcome is still unknown.");
            receipt["hint"] = json!("Check this same paper intent again.");
            return Ok(decorate(
                ctx,
                account,
                record
                    .map_or(run_id, |record| Some(record.event.run_id.as_str())),
                receipt,
            ));
        }
        thread::sleep(left.min(Duration::from_millis(100)));
    }
}

fn decorate(
    ctx: &PaperCtx,
    account: &str,
    run_id: Option<&str>,
    value: Value,
) -> Value {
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
    if let Ok(code) = serde_json::from_value::<Code>(value["code"].clone()) {
        exit = code.exit_code();
        if json {
            let mut error = json!({
                "code": code,
                "message": value["message"],
                "retryable": exit == ExitCode::Rejected,
                "intentKey": value["intentKey"],
            });
            if let Some(hint) = value.get("hint") {
                error["hint"] = hint.clone();
            }
            value["error"] = error;
        }
    }
    emit(value, json, render)?;
    Ok(exit)
}

struct Record<'a> {
    key: &'a str,
    event: &'a Event,
    terminal: Option<&'a Event>,
}

fn records<'a>(
    events: &'a [Event],
    account: &str,
    run_id: Option<&str>,
    key: Option<&str>,
) -> Vec<Record<'a>> {
    let mut records = Vec::<Record<'a>>::new();
    let mut indices = HashMap::new();
    for event in events.iter().filter(|event| {
        event.account == account
            && (key.is_some() || Some(event.run_id.as_str()) == run_id)
    }) {
        if let Some(intent) = &event.intent
            && key.is_none_or(|key| key == intent.intent_key)
        {
            records.push(Record {
                key: &intent.intent_key,
                event,
                terminal: Some(event),
            });
        }
        match &event.kind {
            EventKind::OrderPlaced(order)
                if key.is_none_or(|key| key == order.order_id) =>
            {
                indices.insert(
                    (event.run_id.as_str(), order.order_id.as_str()),
                    records.len(),
                );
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
                if let Some(&index) =
                    indices.get(&(event.run_id.as_str(), order_id.as_str()))
                {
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
            EventKind::PositionClosed(_) => "CLOSE_POSITION",
            EventKind::PositionPartiallyClosed(_) => "DECREASE_POSITION_SIZE",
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
            Some(EventKind::OrderNotFilled {
                reason: NonFillReason::Liquidated,
                ..
            }) => Outcome::Liquidated,
            Some(EventKind::OrderNotFilled { .. }) => Outcome::Failed,
            Some(EventKind::OrderCancelled { .. })
                if self.event.intent.is_none() =>
            {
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
            EventKind::PositionClosed(close)
            | EventKind::PositionPartiallyClosed(close) => Some(close.block),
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
            Some(EventKind::OrderNotFilled { reason, .. }) => {
                Some(match reason {
                    NonFillReason::Slippage => "slippage",
                    NonFillReason::Expired => "expired",
                    NonFillReason::Liquidated => "liquidated",
                    NonFillReason::Cancelled => "cancelled",
                })
            }
            Some(EventKind::OrderRejected { code, .. }) => Some(code),
            Some(EventKind::OrderCancelled { .. })
                if self.event.intent.is_none() =>
            {
                Some("cancelled")
            }
            _ => None,
        }
    }

    fn history(&self) -> Option<Value> {
        let event = self.terminal?;
        let (change, id) = match &event.kind {
            EventKind::OrderFilled { position_id, .. } => {
                ("position_opened", position_id)
            }
            EventKind::OrderCancelled { order_id }
                if self.event.intent.is_some() =>
            {
                ("order_closed_user", order_id)
            }
            EventKind::PositionClosed(close) => {
                ("position_closed_user", &close.position_id)
            }
            EventKind::PositionPartiallyClosed(close) => {
                ("trade_size_decrease", &close.position_id)
            }
            EventKind::TpslChanged { position_id, .. } => {
                ("tpsl_updated", position_id)
            }
            EventKind::LeverageChanged { position_id, .. } => {
                ("leverage_updated", position_id)
            }
            EventKind::MarginChanged { position_id, .. } => {
                ("leverage_updated", position_id)
            }
            _ => return None,
        };
        Some(json!({
            "intentKey": self.key, "tradeChangeType": change, "txHash": null, "evmTxHash": null,
            "block": {"block": self.execution_block(), "block_ts": event.ts},
            "trade": {"id": id, "trader": event.account},
        }))
    }

    fn receipt(&self) -> Value {
        let event = self.terminal.expect("terminal intent");
        let outcome = self.outcome();
        let (order_type, request_block) = match &self.event.kind {
            EventKind::OrderPlaced(order) => {
                (Some(order.order_type), Some(order.placed_block))
            }
            _ => (
                None,
                self.event.intent.as_ref().map(|intent| intent.placed_block),
            ),
        };
        let history = self.history().unwrap_or_default();
        let (mut fill, mut fees) = (Value::Null, Value::Null);
        match &event.kind {
            EventKind::OrderFilled { price, fee_usd, .. } => {
                let EventKind::OrderPlaced(order) = &self.event.kind else {
                    unreachable!()
                };
                let size = order.collateral_usd * order.leverage;
                fill = fill_json(*price, size, Some(order.collateral_usd));
                fees = json!({"opening": fee_usd.to_string(), "closing": null, "borrowing": null});
            }
            EventKind::PositionClosed(close)
            | EventKind::PositionPartiallyClosed(close) => {
                fill = fill_json(close.price, close.collateral_usd, None);
                fill["realizedPnl"] = json!({
                    "basis": "grossBeforeFees",
                    "collateralBaseUnits": (close.pnl_usd * 1_000_000.0).round() as i64,
                    "usd": close.pnl_usd.to_string(),
                    "percent": (close.pnl_usd / close.collateral_usd * 100.0).to_string(),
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
                "positionNow": history["trade"], "positionFeesUsd": fees,
            },
        });
        if let Some(reason) = self.error_code() {
            output["code"] = json!(outcome.code());
            output["keeperErrorCode"] = json!(reason);
            output["message"] =
                json!(format!("Paper intent did not fill: {reason}."));
        }
        output
    }
}

fn fill_json(price: f64, size: f64, escrow: Option<f64>) -> Value {
    json!({
        "price": price.to_string(),
        "sizeCollateralBaseUnits": (size * 1_000_000.0).floor() as i64,
        "sizeCollateralUsd": size.to_string(),
        "oraclePrice": price.to_string(),
        "escrowedCollateralBaseUnits": escrow.map(|usd| (usd * 1_000_000.0).round() as i64),
        "escrowedCollateralUsd": escrow.map(|usd| usd.to_string()),
    })
}
