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
    /// Run a paper operation. `Err` is a problem with the arguments, found
    /// before anything reads the journal or calls Keeper.
    pub(super) async fn paper_tool(
        &self,
        name: &str,
        args: &Map<String, Value>,
    ) -> Result<Value, String> {
        let addr = args.get("addr").and_then(Value::as_str);
        let command = command(name, args).map_err(|error| error.message)?;
        let addr = addr.map(str::to_owned);
        let slots = match &command {
            PaperCommand::Intent(IntentCommand::Wait { .. }) => &self.wait_slots,
            PaperCommand::Trade(_) => &self.paper_trade_slots,
            _ => &self.local_ledger_slots,
        };
        let home = self.env.home.clone();
        let settings = self.settings.clone();
        let result = Self::blocking_work(slots, move || {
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
        .await;
        Ok(result.unwrap_or_else(|error| failure(error, None)))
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

/// CLI wording in shared error text, and what to call it here.
const CLI_WORDING: [(&str, &str); 7] = [
    ("`sai paper init`", "paper_run action=init"),
    ("`sai paper reset`", "paper_run action=reset"),
    ("Run sai paper init", "Call paper_run action=init"),
    ("Run sai market list", "Call market_read view=markets"),
    ("or local for --as", "or local for addr"),
    ("The address passed to --as", "The addr"),
    (
        "Pass --as ADDR or --as local",
        "Pass addr, or use addr=local",
    ),
];

fn failure(error: SaiError, ctx: Option<&PaperCtx>) -> Value {
    let message = CLI_WORDING
        .iter()
        .fold(error.message, |text, (cli, mcp)| text.replace(cli, mcp));
    let mut value = json!({
        "error": log::redact_known(&message),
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
    let window = || {
        let window = WindowArgs {
            since: text("since"),
            until: text("until"),
        };
        // The command parses this again. Its errors name CLI flags.
        window.parse_as("")?;
        Ok::<_, SaiError>(window)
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
            window: window()?,
            market: text("market"),
        }),
        "paper_pnl" => PaperCommand::Pnl(PnlArgs {
            by: choice(args, "by"),
            window: window()?,
        }),
        "paper_stats" => PaperCommand::Stats(window()?),
        "paper_verify" => PaperCommand::Verify(window()?),
        "paper_journal" => {
            let (all_runs, run) = (flag("all_runs"), text("run"));
            if all_runs && run.is_some() {
                return Err(SaiError::usage(
                    "paper_read view=journal takes run or all_runs, not both.",
                ));
            }
            PaperCommand::Journal(JournalArgs { all_runs, run })
        }
        _ => return Err(SaiError::internal()),
    })
}

fn choice<T: ValueEnum>(args: &Map<String, Value>, key: &str) -> Option<T> {
    T::from_str(args.get(key)?.as_str()?, false).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::{TOOLS, routes};

    /// Convert a public call the way the server does.
    fn public(tool: &str, args: Value) -> PaperCommand {
        let tool = TOOLS.iter().find(|listed| listed.name == tool).unwrap();
        let args = args.as_object().unwrap();
        let route = routes::select(tool, args).unwrap();
        let mut args = validation::arguments(tool, Some(route), args)
            .unwrap_or_else(|error| panic!("{}", error.message));
        let operation = route.internal(&mut args);
        command(operation, &args).unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn numbers_and_strings_are_the_same_amount() {
        for amount in [json!("100"), json!(100)] {
            let open = public(
                "paper_trade",
                json!({
                    "action": "open", "market_id": "BTC", "side": "long",
                    "order_type": "market", "amount": amount, "leverage": "2", "slippage": "1",
                }),
            );
            let PaperCommand::Trade(TradeCommand::Open(open)) = open else {
                panic!("expected an open");
            };
            assert_eq!(open.amount, "100");

            let margin = public(
                "paper_trade",
                json!({
                    "action": "margin", "trade_id": "p", "direction": "add", "amount": amount,
                }),
            );
            let PaperCommand::Trade(TradeCommand::Margin(margin)) = margin else {
                panic!("expected a margin change");
            };
            assert_eq!(margin.amount, "100");

            for action in ["fund", "withdraw"] {
                let cash = public("paper_run", json!({"action": action, "amount": amount}));
                let (PaperCommand::Fund(cash) | PaperCommand::Withdraw(cash)) = cash else {
                    panic!("expected a cash change");
                };
                assert_eq!(cash.amount, 100.0);
            }
            for action in ["init", "reset"] {
                let start = public(
                    "paper_run",
                    json!({"action": action, "capital_usd": amount}),
                );
                let (PaperCommand::Init(start) | PaperCommand::Reset(start)) = start else {
                    panic!("expected a new run");
                };
                assert_eq!(start.capital_usd, Some(100.0));
            }
        }
    }

    #[test]
    fn argument_errors_use_tool_names_and_hide_values() {
        let window = |name| {
            format!(
                "{name} must be an RFC 3339 timestamp or a UTC date, such as 2026-12-10T08:30:00Z or 2026-12-10."
            )
        };
        let mut cases = vec![(
            "paper_journal",
            json!({"run": "marked", "all_runs": true}),
            "paper_read view=journal takes run or all_runs, not both.".to_owned(),
        )];
        for operation in ["paper_fills", "paper_pnl", "paper_stats", "paper_verify"] {
            cases.extend([
                (operation, json!({"since": "marked"}), window("since")),
                (operation, json!({"until": "marked"}), window("until")),
                (
                    operation,
                    json!({"since": "2026-12-11", "until": "2026-12-10"}),
                    "since must be at or before until.".to_owned(),
                ),
            ]);
        }
        for (operation, args, expected) in cases {
            let error = command(operation, args.as_object().unwrap()).err().unwrap();
            assert_eq!(error.message, expected, "{operation} {args}");
        }
    }
}
