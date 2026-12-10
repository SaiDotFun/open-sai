use std::collections::BTreeMap;

use chrono::{DateTime, FixedOffset, Utc};
use clap::Subcommand;
use sai_core::{
    errors::{Code, SaiError},
    keeper::{self, Keeper},
    log::EventContext,
    paper::{
        events::{CloseType, Event, EventKind, Order, OrderType, Side},
        state::{ClosedPosition, Position, Run, fold},
    },
    settings::Key,
    trade::paper_liquidation_mark,
};
use serde_json::{Map, Value, json};

use super::PaperCtx;

const USDC_BASE_UNITS: f64 = 1_000_000.0;

#[derive(Subcommand)]
pub(crate) enum AccountCommand {
    /// Show paper funds, open positions, and pending orders.
    Overview {
        #[arg(long = "as", value_name = "ADDR")]
        addr: Option<String>,
    },
    /// List paper positions and pending orders.
    Positions { addr: Option<String> },
    /// Show starting capital, cash, margin, and equity.
    Balances {
        addr: Option<String>,
        /// Accepted for compatibility with live balances.
        #[arg(long)]
        ws_endpoint: Option<String>,
    },
    /// List closed paper positions in the current run.
    History { addr: Option<String> },
}

impl AccountCommand {
    pub(crate) fn account_override(&self) -> Option<&str> {
        match self {
            Self::Overview { addr }
            | Self::Positions { addr }
            | Self::Balances { addr, .. }
            | Self::History { addr } => addr.as_deref(),
        }
    }
}

pub(crate) fn run(ctx: &PaperCtx, args: AccountCommand) -> Result<Value, SaiError> {
    if let AccountCommand::Balances {
        ws_endpoint: Some(endpoint),
        ..
    } = &args
    {
        Key::KeeperWsEndpoint.parse_value(endpoint)?;
    }
    let events = ctx.read_events()?;
    let book = fold(&events);
    let run = book.current_run(&ctx.account);
    if matches!(args, AccountCommand::History { .. }) {
        let history = history(&events, run, &ctx.account);
        return Ok(output(ctx, run, json!({"perp": {"tradeHistory": history}})));
    }

    let snapshot = marks(ctx, run, !matches!(args, AccountCommand::Balances { .. }))?;
    Ok(account_snapshot(
        ctx,
        args,
        &events,
        run,
        &snapshot,
        Utc::now(),
    ))
}

fn account_snapshot(
    ctx: &PaperCtx,
    args: AccountCommand,
    events: &[Event],
    run: Option<&Run>,
    snapshot: &Marks,
    now: DateTime<Utc>,
) -> Value {
    let positions: Vec<_> = run
        .into_iter()
        .flat_map(|run| run.positions.values())
        .map(|position| position_row(position, snapshot.get_order(&position.order), now))
        .collect();
    let pending: Vec<_> = run
        .into_iter()
        .flat_map(|run| run.orders.values())
        .map(|order| pending_row(order, snapshot.get_order(order)))
        .collect();
    let pnl = positions
        .iter()
        .map(|row| row["unrealizedPnlUsd"].as_f64())
        .sum::<Option<f64>>();
    let value = match args {
        AccountCommand::Overview { .. } => {
            let balance = balances(events, run, &ctx.account, pnl);
            let cash = balance["balanceUsd"].as_f64();
            let (queued, resting): (Vec<_>, Vec<_>) = pending
                .into_iter()
                .partition(|row| row["orderType"] == "market");
            json!({
                "addr": ctx.account,
                "addrSource": "paper",
                "balances": {
                    "fetchedAt": now,
                    "data": {
                        "balance": {"usd": cash},
                        "credits": {"usd": null},
                        "unsettled": {"usd": null},
                    },
                    "paper": balance,
                },
                "positions": {
                    "fetchedAt": now,
                    "data": {
                        "items": positions,
                        "unrealizedPnlUsd": pnl,
                        "unrealizedPnlBasis": "Gross price PnL",
                    },
                },
                "pendingOrders": {"fetchedAt": now, "data": resting},
                "queuedMarketOrders": {"fetchedAt": now, "data": queued},
                "prices": {"fetchedAt": snapshot.fetched_at, "data": snapshot.rows()},
                "blockingIntents": {"fetchedAt": now, "data": []},
                "session": {"fetchedAt": now, "data": {"connected": false}},
            })
        }
        AccountCommand::Positions { .. } => {
            let trades: Vec<_> = positions
                .into_iter()
                .map(|row| trade_row(&ctx.account, row, true))
                .chain(
                    pending
                        .into_iter()
                        .filter(|row| row["orderType"] != "market")
                        .map(|row| trade_row(&ctx.account, row, false)),
                )
                .collect();
            json!({"perp": {"trades": trades}})
        }
        AccountCommand::Balances { .. } => {
            let mut balance = balances(events, run, &ctx.account, pnl);
            let rows: Vec<_> = balance["balanceUsd"].as_f64().into_iter().map(|cash| {
                json!({
                    "amount": format!("{:.0}", cash * USDC_BASE_UNITS),
                    "usd_value": cash,
                    "lastUpdatedBlock": null,
                    "sourceBlock": null,
                    "sourceAt": null,
                    "sourceAgeSeconds": null,
                    "stale": null,
                    "token_info": {"name": "Paper USDC", "symbol": "USDC", "decimals": 6, "type": "sai"},
                })
            }).collect();
            balance["data"] = json!({"userBalances": rows});
            balance
        }
        AccountCommand::History { .. } => unreachable!(),
    };
    output(ctx, run, value)
}

pub(super) fn output(ctx: &PaperCtx, run: Option<&Run>, mut value: Value) -> Value {
    value["runId"] = json!(run.map(|run| &run.id));
    ctx.output(value)
}

pub(super) fn run_events<'a>(
    events: &'a [Event],
    run: Option<&'a Run>,
    account: &'a str,
) -> impl DoubleEndedIterator<Item = &'a Event> {
    events.iter().filter(move |event| {
        event.account == account && run.is_some_and(|run| event.run_id == run.id)
    })
}

fn balances(events: &[Event], run: Option<&Run>, account: &str, pnl: Option<f64>) -> Value {
    let (funded, withdrawn) =
        run_events(events, run, account).fold((0.0, 0.0), |totals, event| match event.kind {
            EventKind::Funded { amount_usd } => (totals.0 + amount_usd, totals.1),
            EventKind::Withdrawn { amount_usd } => (totals.0, totals.1 + amount_usd),
            _ => totals,
        });
    json!({
        "startingCapitalUsd": run.map(|run| run.starting_capital_usd),
        "fundedUsd": funded,
        "withdrawnUsd": withdrawn,
        "netFundingUsd": funded - withdrawn,
        "balanceUsd": run.map(|run| run.balance_usd),
        "marginInUseUsd": run.map(Run::margin_in_use_usd),
        "availableUsd": run.map(Run::available_usd),
        "unrealizedPnlUsd": pnl,
        "equityUsd": run.zip(pnl).map(|(run, pnl)| run.balance_usd + pnl),
    })
}

fn order_fields(order: &Order, mark: Option<&Mark>) -> Value {
    json!({
        "market": mark.map_or(order.market.as_str(), |mark| &mark.symbol),
        "marketId": order.market_id.or_else(|| mark.and_then(|m| m.market_id)).or_else(|| order.market.parse::<u64>().ok()),
        "side": order.side,
        "orderType": order.order_type,
        "collateralToken": "USDC",
        "collateralBaseUnits": (order.collateral_usd * USDC_BASE_UNITS).round(),
        "collateralUsd": order.collateral_usd,
        "leverage": order.leverage,
        "sizeUsd": order.collateral_usd * order.leverage,
        "quoteToken": "USD",
        "takeProfitPriceUsd": order.tp,
        "stopLossPriceUsd": order.sl,
    })
}

fn pending_row(order: &Order, mark: Option<&Mark>) -> Value {
    let mut row = order_fields(order, mark);
    let price = mark.map(|mark| mark.price);
    row["id"] = json!(order.order_id);
    row["status"] = json!(if order.order_type == OrderType::Market {
        "pending"
    } else {
        "resting"
    });
    row["triggerPriceUsd"] = json!(order.trigger_price);
    row["markPriceUsd"] = json!(price);
    row["armedBlock"] = json!(order.trigger_price.map(|_| order.placed_block));
    row["distancePercent"] = json!(distance(
        price,
        order.trigger_price,
        trigger_above_mark(order)
    ));
    row
}

fn position_row(position: &Position, mark: Option<&Mark>, now: DateTime<Utc>) -> Value {
    let order = &position.order;
    let entry = position.entry_price;
    let long = order.side == Side::Long;
    let price = mark.map(|mark| mark.price);
    let liquidation = paper_liquidation_mark(
        entry,
        long,
        order.collateral_usd,
        position.open_fee_usd,
        order.leverage,
    );
    let collateral = (order.collateral_usd - position.open_fee_usd).max(0.0);
    let pnl_pct =
        price.map(|price| ((price - entry) / entry) * direction(long) * order.leverage * 100.0);
    let time_open = timestamp(&position.opened_at)
        .map(|opened| now.signed_duration_since(opened).num_seconds().max(0));
    let Value::Object(fields) = json!({
        "id": position.id,
        "entryPriceUsd": entry,
        "markPriceUsd": price,
        "markSource": mark.map(Mark::source),
        "liquidationPriceUsd": liquidation,
        "liquidationDistancePercent": distance(price, liquidation, !long),
        "takeProfitDistancePercent": distance(price, order.tp, long),
        "stopLossDistancePercent": distance(price, order.sl, !long),
        "unrealizedPnlUsd": pnl_pct.map(|pct| collateral * pct / 100.0),
        "unrealizedPnlPercent": pnl_pct,
        "unrealizedPnlBasis": "Gross price PnL",
        "openedAt": position.opened_at,
        "openedBlock": position.opened_block,
        "timeOpenSeconds": time_open,
    }) else {
        unreachable!();
    };
    let mut row = order_fields(order, mark);
    row.as_object_mut().expect("order object").extend(fields);
    row
}

fn trade_row(account: &str, mut row: Value, filled: bool) -> Value {
    let trade_type = if filled {
        json!("trade")
    } else {
        row["orderType"].clone()
    };
    let open_key = if filled {
        "entryPriceUsd"
    } else {
        "triggerPriceUsd"
    };
    row["trader"] = json!(account);
    row["isOpen"] = json!(true);
    row["isLong"] = json!(row["side"] == "long");
    row["tradeType"] = trade_type;
    row["collateralAmount"] = row["collateralBaseUnits"].clone();
    row["openPrice"] = row[open_key].clone();
    row["tp"] = row["takeProfitPriceUsd"].clone();
    row["sl"] = row["stopLossPriceUsd"].clone();
    row["state"] = if filled {
        let pnl = row["unrealizedPnlUsd"].as_f64();
        let collateral = row["collateralBaseUnits"].as_f64();
        json!({
            "liquidationPrice": row["liquidationPriceUsd"],
            "pnlCollateral": pnl.map(|usd| usd * USDC_BASE_UNITS),
            "pnlPct": row["unrealizedPnlPercent"],
            "positionValue": pnl.zip(collateral).map(|(usd, collateral)| {
                collateral + usd * USDC_BASE_UNITS
            }),
        })
    } else {
        Value::Null
    };
    row["perpBorrowing"] = json!({
        "marketId": row["marketId"],
        "baseToken": {"symbol": row["market"]},
        "collateralToken": {"symbol": "USDC"},
    });
    row
}

fn history(events: &[Event], run: Option<&Run>, account: &str) -> Vec<Value> {
    let mut partial_closes = BTreeMap::new();
    let mut opening_fees = BTreeMap::new();
    let mut close_keys = BTreeMap::new();
    for event in run_events(events, run, account) {
        match &event.kind {
            EventKind::OrderFilled {
                position_id,
                fee_usd,
                ..
            } => {
                opening_fees.insert(position_id, *fee_usd);
            }
            EventKind::PositionPartiallyClosed(close) => {
                let (pnl, fees) = partial_closes
                    .entry(&close.position_id)
                    .or_insert((0.0, 0.0));
                *pnl += close.pnl_usd;
                *fees += close.fee_usd;
            }
            EventKind::PositionClosed(close) => {
                if let Some(intent) = &event.intent {
                    close_keys.insert(&close.position_id, intent.intent_key.as_str());
                }
            }
            _ => {}
        }
    }
    run.into_iter()
        .flat_map(|run| run.closed_positions.iter().rev())
        .map(|closed| {
            let (partial_pnl, partial_fees) = partial_closes
                .get(&closed.position.id)
                .copied()
                .unwrap_or_default();
            let opening_fee = opening_fees
                .get(&closed.position.id)
                .copied()
                .unwrap_or(closed.position.open_fee_usd);
            let intent_key = close_keys.get(&closed.position.id).copied();
            history_row(
                account,
                closed,
                opening_fee,
                partial_pnl,
                partial_fees,
                intent_key,
            )
        })
        .collect()
}

fn history_row(
    account: &str,
    closed: &ClosedPosition,
    opening_fee: f64,
    partial_pnl: f64,
    partial_fees: f64,
    intent_key: Option<&str>,
) -> Value {
    let position = &closed.position;
    let close = &closed.close;
    let change = match close.close_type {
        CloseType::User => "position_closed_user",
        CloseType::Tp => "position_closed_tp",
        CloseType::Sl => "position_closed_sl",
        CloseType::Liquidation => "position_liquidated",
    };
    let hold_time = timestamp(&closed.closed_at)
        .zip(timestamp(&position.opened_at))
        .map(|(closed, opened)| closed.signed_duration_since(opened).num_seconds().max(0));
    json!({
        "id": position.id,
        "intentKey": intent_key,
        "tradeChangeType": change,
        "txHash": null,
        "evmTxHash": null,
        "block": {"block": close.block, "block_ts": closed.closed_at},
        "trade": {"id": position.id, "trader": account},
        "market": position.order.market,
        "side": position.order.side,
        "entryPriceUsd": position.entry_price,
        "exitPriceUsd": close.price,
        "realizedPnlUsd": partial_pnl + close.pnl_usd,
        "openingFeeUsd": opening_fee,
        "closingFeeUsd": partial_fees + close.fee_usd,
        "feesUsd": opening_fee + partial_fees + close.fee_usd,
        "openedAt": position.opened_at,
        "closedAt": closed.closed_at,
        "holdTimeSeconds": hold_time,
        "closeType": close.close_type,
    })
}

pub(super) fn timestamp(value: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(value).ok()
}

fn direction(up: bool) -> f64 {
    if up { 1.0 } else { -1.0 }
}

pub(super) fn distance(mark: Option<f64>, trigger: Option<f64>, up: bool) -> Option<f64> {
    let (mark, trigger) = mark.zip(trigger)?;
    Some(((trigger - mark) / mark) * direction(up) * 100.0)
}

pub(super) fn trigger_above_mark(order: &Order) -> bool {
    (order.order_type == OrderType::Stop) == (order.side == Side::Long)
}

#[derive(Default)]
pub(super) struct Marks {
    by_symbol: BTreeMap<String, Mark>,
    by_market: BTreeMap<u64, Mark>,
    fetched_at: Option<DateTime<Utc>>,
}

#[derive(Clone)]
pub(super) struct Mark {
    pub price: f64,
    market_id: Option<u64>,
    block: Value,
    token_id: Value,
    symbol: String,
}

impl Mark {
    fn source(&self) -> Value {
        json!({"sourceBlock": self.block["block"], "sourceAt": self.block["block_ts"]})
    }
}

impl Marks {
    pub(super) fn get_order(&self, order: &Order) -> Option<&Mark> {
        if let Some(id) = order.market_id {
            return self.by_market.get(&id);
        }
        let market = &order.market;
        if let Ok(id) = market.parse::<u64>() {
            self.by_market.get(&id)
        } else {
            self.by_symbol.get(&market.to_ascii_uppercase())
        }
    }

    fn rows(&self) -> Vec<Value> {
        self.by_symbol
            .values()
            .map(|mark| {
                json!({"tokenId": mark.token_id, "token": mark.symbol, "usd": mark.price,
                "sourceBlock": mark.block["block"], "sourceAt": mark.block["block_ts"]})
            })
            .collect()
    }
}

pub(super) fn marks(
    ctx: &PaperCtx,
    run: Option<&Run>,
    include_orders: bool,
) -> Result<Marks, SaiError> {
    if run.is_none_or(|run| run.positions.is_empty() && (!include_orders || run.orders.is_empty()))
    {
        return Ok(Marks::default());
    }

    let keeper = Keeper::new(ctx.settings.endpoint(), EventContext::quiet());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| SaiError::internal())?;
    let result = runtime.block_on(async {
        let (mut prices, markets) = tokio::try_join!(
            keeper.read_until(
                keeper::PRICES,
                Map::new(),
                keeper::TIMEOUT,
                crate::reads::interrupted()
            ),
            keeper.read_until(
                keeper::MARKETS,
                Map::new(),
                keeper::TIMEOUT,
                crate::reads::interrupted()
            ),
        )?;
        keeper::normalize_market_price_timestamps(&mut prices);
        parse_marks(&prices, &markets)
    });
    runtime.shutdown_background();
    result
}

fn parse_marks(
    prices: &Map<String, Value>,
    markets: &Map<String, Value>,
) -> Result<Marks, SaiError> {
    let rows = prices
        .get("oracle")
        .and_then(|oracle| oracle["tokenPricesUsd"].as_array())
        .ok_or_else(|| {
            SaiError::new(Code::KeeperError, "Keeper returned no paper price snapshot")
        })?;
    let mut marks = Marks {
        fetched_at: Some(Utc::now()),
        ..Marks::default()
    };
    let prices: BTreeMap<_, _> = rows
        .iter()
        .filter_map(|row| {
            let id = row["token"]["id"].as_u64()?;
            let price = row["priceUsd"]
                .as_f64()
                .or_else(|| row["priceUsd"].as_str()?.parse().ok())
                .filter(|price| price.is_finite() && *price > 0.0)?;
            Some((id, (price, &row["lastUpdatedBlock"])))
        })
        .collect();
    for row in keeper::usdc_markets(markets)? {
        let base = &row["baseToken"];
        let (Some(id), Some(symbol), Some(market_id)) = (
            base["id"].as_u64(),
            base["symbol"].as_str(),
            row["marketId"].as_u64(),
        ) else {
            continue;
        };
        if let Some(&(price, block)) = prices.get(&id) {
            let mark = Mark {
                price,
                market_id: Some(market_id),
                block: block.clone(),
                token_id: json!(id),
                symbol: symbol.into(),
            };
            marks.by_market.insert(market_id, mark.clone());
            marks
                .by_symbol
                .entry(symbol.to_ascii_uppercase())
                .or_insert(mark);
        }
    }
    Ok(marks)
}

pub(crate) fn render(value: &Value) {
    if value.get("positions").is_some() {
        render_balances(&value["balances"]["paper"]);
        render_positions(&value["positions"]["data"]["items"]);
        super::orders::render_orders(&value["pendingOrders"]["data"], "Pending orders");
        if rows(&value["queuedMarketOrders"]["data"]).next().is_some() {
            super::orders::render_orders(
                &value["queuedMarketOrders"]["data"],
                "Queued market orders",
            );
        }
    } else if let Some(trades) = value["perp"].get("trades") {
        render_positions(trades);
        let pending = Value::Array(
            rows(trades)
                .filter(|row| row["tradeType"] != "trade")
                .cloned()
                .collect(),
        );
        super::orders::render_orders(&pending, "Pending orders");
    } else if let Some(history) = value["perp"].get("tradeHistory") {
        println!("Closed positions");
        for row in rows(history) {
            println!(
                "  {} {} {}  Exit {}  PnL {}  Fees {}  Held {}s  {}",
                text(&row["id"]),
                text(&row["market"]),
                text(&row["side"]),
                display(&row["exitPriceUsd"]),
                display(&row["realizedPnlUsd"]),
                display(&row["feesUsd"]),
                display(&row["holdTimeSeconds"]),
                text(&row["closeType"]),
            );
        }
    } else {
        render_balances(value);
    }
}

fn render_balances(value: &Value) {
    for (label, key) in [
        ("Starting capital", "startingCapitalUsd"),
        ("Funded", "fundedUsd"),
        ("Withdrawn", "withdrawnUsd"),
        ("Balance", "balanceUsd"),
        ("Margin in use", "marginInUseUsd"),
        ("Available", "availableUsd"),
        ("Equity", "equityUsd"),
    ] {
        println!("  {label:17} {} USD", display(&value[key]));
    }
}

fn render_positions(value: &Value) {
    println!("Open positions");
    for row in rows(value) {
        if row.get("entryPriceUsd").is_none() {
            continue;
        }
        println!(
            "  {} {} {}  Entry {}  Mark {}  Liquidation {}  PnL {} USD  Open {}s",
            text(&row["id"]),
            text(&row["market"]),
            text(&row["side"]),
            display(&row["entryPriceUsd"]),
            display(&row["markPriceUsd"]),
            display(&row["liquidationPriceUsd"]),
            display(&row["unrealizedPnlUsd"]),
            display(&row["timeOpenSeconds"]),
        );
        println!(
            "    TP {} ({}%)  SL {} ({}%)",
            display(&row["takeProfitPriceUsd"]),
            display(&row["takeProfitDistancePercent"]),
            display(&row["stopLossPriceUsd"]),
            display(&row["stopLossDistancePercent"]),
        );
    }
}

pub(super) fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

pub(super) fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("-")
}

pub(super) fn display(value: &Value) -> String {
    match value.as_f64() {
        Some(number) => number.to_string(),
        None => "-".into(),
    }
}
