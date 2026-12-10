use std::borrow::Cow;

use clap::ValueEnum;
use rmcp::model::Tool;
use sai_core::{
    errors::{Code, SaiError},
    log,
    paper::{engine::engine_error, events::Origin},
    wait,
};
use serde_json::{Map, Value, json};

use super::{MCP_WAIT_DEFAULT, MCP_WAIT_LIMIT, SaiMcp, validation};
use crate::paper::{
    PaperCommand, PaperCtx,
    account::AccountCommand,
    engine,
    intent::{IntentCommand, outcome_error},
    journal::JournalArgs,
    orders::{FillsArgs, OrdersArgs},
    report::{PnlArgs, WindowArgs},
    run::{AmountArgs, StartArgs},
    trade::{
        CloseArgs, LeverageArgs, MarginArgs, OpenArgs, PartialCloseArgs, SubmitArgs, TpslArgs,
        TradeArgs, TradeCommand,
    },
};

pub(super) fn tools(live: &[Tool]) -> Vec<Tool> {
    let mut tools = Vec::new();
    for (name, description) in [
        (
            "trade_open",
            "Place a paper market, limit, or stop order using the current Keeper price.",
        ),
        (
            "trade_close",
            "Close a paper position or cancel an entry order.",
        ),
        (
            "trade_partial_close",
            "Close a whole percentage of a paper position.",
        ),
        ("trade_cancel", "Cancel a paper entry order by its ID."),
        (
            "trade_tpsl",
            "Set or clear a paper position's take-profit and stop-loss.",
        ),
        (
            "trade_leverage",
            "Set the target leverage of a paper position.",
        ),
        ("trade_margin", "Add or remove margin on a paper position."),
        (
            "intent_status",
            "Read paper intent outcomes from the journal.",
        ),
        (
            "intent_wait",
            "Wait for a paper intent outcome. Defaults to 10 seconds, with a 55-second limit.",
        ),
        (
            "account_overview",
            "Show paper funds, positions, pending orders, and prices.",
        ),
        (
            "account_positions",
            "List paper positions and pending orders.",
        ),
        ("account_balances", "Show paper cash, margin, and equity."),
        (
            "account_history",
            "List closed paper positions in the current run.",
        ),
    ] {
        let template = if name == "trade_cancel" {
            "trade_close"
        } else {
            name
        };
        let live = live
            .iter()
            .find(|tool| tool.name == template)
            .expect("live tool schema");
        let mut properties = live.input_schema["properties"].as_object().unwrap().clone();
        let mut required = live
            .input_schema
            .get("required")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if name.starts_with("trade_") {
            properties.shift_remove("preview_digest");
            properties.shift_remove("allow_concurrent_open");
            required.retain(|field| field != "preview_digest");
            properties.insert(
                "reason".into(),
                json!({
                    "anyOf": [{"type": "string"}, {"type": "null"}],
                    "description": "Reason to record in the paper journal."
                }),
            );
            if let Some(id) = properties.get_mut("trade_id") {
                *id = json!({
                    "anyOf": [{"type": "string"}, {"type": "integer"}],
                    "description": "Paper position ID or entry order ID."
                });
            }
            if let Some(price) = properties.get_mut("reference_price") {
                price["description"] = json!(
                    "Compatibility field. Paper takes its reference price from Keeper at placement."
                );
            }
        }
        if name == "trade_cancel" {
            properties.shift_remove("cancel_order");
        }
        tools.push(tool(name, description, properties, required));
    }

    let start = json!({
        "capital_usd": {"type": "number", "description": "Starting capital in USD. Defaults to the paper setting."},
        "relay_delay_blocks": {"type": "integer", "description": "Execution delay in oracle blocks. Defaults to the paper setting."}
    });
    let cash = json!({"amount": {"type": "number", "description": "Amount in USD."}});
    let window = json!({
        "since": {"type": "string", "description": "Inclusive start, as an RFC 3339 timestamp or UTC date."},
        "until": {"type": "string", "description": "Inclusive end, as an RFC 3339 timestamp or UTC date."}
    });
    let mut pnl = window.clone();
    pnl["by"] = json!({"type": "string", "enum": ["market", "day", "position"]});
    for (name, description, properties, required) in [
        ("init", "Start a paper run.", start.clone(), vec![]),
        (
            "fund",
            "Add cash to the current paper run.",
            cash.clone(),
            vec![json!("amount")],
        ),
        (
            "withdraw",
            "Withdraw available cash from the current paper run.",
            cash,
            vec![json!("amount")],
        ),
        (
            "reset",
            "Settle the current paper run and start another.",
            start,
            vec![],
        ),
        ("runs", "List the account's paper runs.", json!({}), vec![]),
        (
            "orders",
            "List paper entry orders and armed triggers.",
            json!({
                "all": {"type": "boolean", "description": "Include completed and cancelled entry orders."}
            }),
            vec![],
        ),
        (
            "fills",
            "List paper fills and non-fills.",
            json!({
                "since": {"type": "string", "description": "Inclusive start as an RFC 3339 timestamp."},
                "market": {"type": "string", "description": "Market symbol or ID."}
            }),
            vec![],
        ),
        ("pnl", "Show paper profit and loss.", pnl, vec![]),
        (
            "stats",
            "Show paper trading statistics.",
            window.clone(),
            vec![],
        ),
        (
            "verify",
            "Check paper cash, orders, and positions against the journal.",
            window,
            vec![],
        ),
        (
            "journal",
            "Read paper journal events. Select a run or include every run.",
            json!({
                "run": {"type": "string", "description": "Historical run ID."},
                "all_runs": {"type": "boolean", "description": "Include every run for the account."}
            }),
            vec![],
        ),
    ] {
        tools.push(tool(
            name,
            description,
            properties.as_object().unwrap().clone(),
            required,
        ));
    }
    tools
}

fn tool(
    name: &str,
    description: &'static str,
    mut properties: Map<String, Value>,
    required: Vec<Value>,
) -> Tool {
    properties.insert("addr".into(), json!({
        "anyOf": [{"type": "string"}, {"type": "null"}],
        "description": "Select a connected account or local. Defaults to the active account, then local if signed out."
    }));
    let name = format!("paper_{name}");
    let input = json!({
        "type": "object", "properties": properties, "required": required,
        "additionalProperties": false
    });
    let output = json!({
        "type": "object",
        "properties": {
            "mode": {"const": "paper"},
            "account": {"type": ["string", "null"]},
            "runId": {"type": ["string", "null"]},
            "error": {"type": ["string", "object"]},
            "code": {"type": "string"}
        },
        "required": ["mode", "account", "runId"],
        "additionalProperties": true
    });
    Tool::new_with_raw(
        name,
        Some(Cow::Borrowed(description)),
        input.as_object().unwrap().clone(),
    )
    .with_raw_output_schema(output.as_object().unwrap().clone().into())
}

impl SaiMcp {
    pub(super) async fn paper_tool(&self, name: &str, args: &Map<String, Value>) -> Value {
        let addr = args.get("addr").and_then(Value::as_str);
        let command = match command(name, args) {
            Ok(command) => command,
            Err(error) => return failure(error, None),
        };
        let addr = addr.map(str::to_owned);
        let slots = match &command {
            PaperCommand::Intent(IntentCommand::Wait { .. }) => &self.wait_slots,
            PaperCommand::Trade(_) => &self.paper_trade_slots,
            _ => &self.local_ledger_slots,
        };
        let home = self.env.home.clone();
        let settings = self.settings.clone();
        Self::blocking_work(slots, move || {
            let ctx =
                PaperCtx::from_settings(&home, settings, addr.as_deref(), &command, Origin::Mcp);
            Ok(match ctx {
                Ok(mut ctx) => match command.result(&mut ctx) {
                    Ok((mut value, _)) => {
                        if let Some((Code::OutcomeUnknown, error)) = outcome_error(&value) {
                            value["error"] = error;
                        }
                        value
                    }
                    Err(error) => failure(error, Some(&ctx)),
                },
                Err(error) => failure(error, None),
            })
        })
        .await
        .unwrap_or_else(|error| failure(error, None))
    }

    pub(super) async fn paper_info(&self) -> Value {
        let home = self.env.home.clone();
        let settings = self.settings.clone();
        Self::blocking_work(&self.local_ledger_slots, move || {
            let ctx =
                PaperCtx::from_settings(&home, settings, None, &PaperCommand::Runs, Origin::Mcp)?;
            let engine = if ctx.paths.engine_lock.try_exists().map_err(engine_error)? {
                engine::status(&ctx.paths)?
            } else {
                json!({"running": false, "status": null})
            };
            Ok(ctx.output(json!({"available": true, "engine": engine})))
        })
        .await
        .unwrap_or_else(|error| {
            let mut value = failure(error, None);
            value["available"] = json!(false);
            value["engine"] = Value::Null;
            value
        })
    }
}

fn failure(error: SaiError, ctx: Option<&PaperCtx>) -> Value {
    let mut value = json!({
        "error": log::redact_known(&error.message),
        "code": error.code,
        "mode": "paper",
        "account": null,
        "runId": null,
    });
    if let Some(key) = error.intent_key {
        value["intentKey"] = json!(key);
    }
    match ctx {
        Some(ctx) => {
            value["runId"] = json!(ctx.run_id);
            ctx.output(value)
        }
        None => value,
    }
}

fn command(name: &str, args: &Map<String, Value>) -> Result<PaperCommand, SaiError> {
    let text = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_owned);
    let number = |key: &str| args.get(key).and_then(validation::float_value);
    let flag = |key: &str| args.get(key).and_then(Value::as_bool).unwrap_or_default();
    let identifier = |key: &str| text(key).unwrap_or_else(|| args[key].to_string());
    let options = || SubmitArgs {
        reason: text("reason"),
        wait: false,
    };
    let trade = || TradeArgs {
        trade_id: identifier("trade_id"),
        options: options(),
    };
    let start = || {
        let relay_delay_blocks = args
            .get("relay_delay_blocks")
            .map(|value| {
                value
                    .as_u64()
                    .ok_or_else(|| SaiError::usage("Expected nonnegative relay_delay_blocks."))
            })
            .transpose()?;
        Ok::<_, SaiError>(StartArgs {
            capital_usd: number("capital_usd"),
            relay_delay_blocks,
        })
    };
    let amount = || AmountArgs {
        amount: number("amount").expect("validated amount"),
    };
    let window = || WindowArgs {
        since: text("since"),
        until: text("until"),
    };
    let addr = || text("addr");
    Ok(match name {
        "paper_init" => PaperCommand::Init(start()?),
        "paper_reset" => PaperCommand::Reset(start()?),
        "paper_fund" => PaperCommand::Fund(amount()),
        "paper_withdraw" => PaperCommand::Withdraw(amount()),
        "paper_runs" => PaperCommand::Runs,
        "paper_trade_open" => PaperCommand::Trade(TradeCommand::Open(OpenArgs {
            market: identifier("market_id"),
            side: choice(args, "side").expect("validated side"),
            order_type: choice(args, "order_type").expect("validated order type"),
            amount: identifier("amount"),
            leverage: identifier("leverage"),
            price: text("price"),
            slippage: identifier("slippage"),
            take_profit: text("take_profit"),
            stop_loss: text("stop_loss"),
            options: options(),
        })),
        "paper_trade_close" => PaperCommand::Trade(TradeCommand::Close(CloseArgs {
            trade: trade(),
            cancel_order: flag("cancel_order"),
        })),
        "paper_trade_cancel" => PaperCommand::Trade(TradeCommand::Cancel(trade())),
        "paper_trade_partial_close" => {
            PaperCommand::Trade(TradeCommand::PartialClose(PartialCloseArgs {
                trade: trade(),
                percent: identifier("percent"),
                lcd_endpoint: None,
            }))
        }
        "paper_trade_tpsl" => PaperCommand::Trade(TradeCommand::Tpsl(TpslArgs {
            trade: trade(),
            take_profit: text("take_profit"),
            stop_loss: text("stop_loss"),
            clear_take_profit: flag("clear_take_profit"),
            clear_stop_loss: flag("clear_stop_loss"),
        })),
        "paper_trade_leverage" => PaperCommand::Trade(TradeCommand::Leverage(LeverageArgs {
            trade: trade(),
            leverage: identifier("leverage"),
        })),
        "paper_trade_margin" => PaperCommand::Trade(TradeCommand::Margin(MarginArgs {
            trade: trade(),
            direction: identifier("direction"),
            amount: identifier("amount"),
            lcd_endpoint: None,
            max_collateral_usd: None,
        })),
        "paper_intent_status" => PaperCommand::Intent(IntentCommand::Status {
            addr: addr(),
            key: text("key"),
        }),
        "paper_intent_wait" => {
            let seconds = number("timeout").unwrap_or(MCP_WAIT_DEFAULT.as_secs_f64());
            wait::validate_timeout(seconds)?;
            PaperCommand::Intent(IntentCommand::Wait {
                addr: addr(),
                identity: identifier("key"),
                key: None,
                timeout: seconds.min(MCP_WAIT_LIMIT.as_secs_f64()).to_string(),
            })
        }
        "paper_account_overview" => {
            PaperCommand::Account(AccountCommand::Overview { addr: addr() })
        }
        "paper_account_positions" => {
            PaperCommand::Account(AccountCommand::Positions { addr: addr() })
        }
        "paper_account_balances" => PaperCommand::Account(AccountCommand::Balances {
            addr: addr(),
            ws_endpoint: None,
        }),
        "paper_account_history" => PaperCommand::Account(AccountCommand::History { addr: addr() }),
        "paper_orders" => PaperCommand::Orders(OrdersArgs { all: flag("all") }),
        "paper_fills" => PaperCommand::Fills(FillsArgs {
            since: text("since")
                .map(|since| since.parse())
                .transpose()
                .map_err(|_| SaiError::usage("Expected an RFC 3339 timestamp for since."))?,
            market: text("market"),
        }),
        "paper_pnl" => PaperCommand::Pnl(PnlArgs {
            by: choice(args, "by"),
            window: window(),
        }),
        "paper_stats" => PaperCommand::Stats(window()),
        "paper_verify" => PaperCommand::Verify(window()),
        "paper_journal" => {
            let (all_runs, run) = (flag("all_runs"), text("run"));
            if all_runs && run.is_some() {
                return Err(SaiError::usage("Select either all_runs or run."));
            }
            PaperCommand::Journal(JournalArgs { all_runs, run })
        }
        _ => return Err(SaiError::internal()),
    })
}

fn choice<T: ValueEnum>(args: &Map<String, Value>, key: &str) -> Option<T> {
    T::from_str(args.get(key)?.as_str()?, false).ok()
}
