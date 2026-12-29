use clap::ValueEnum;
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
        // Never ignore an end date that the command cannot apply yet.
        "paper_fills" if args.contains_key("until") => {
            return Err(SaiError::usage(
                "paper_read view=fills cannot use until yet.",
            ));
        }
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
