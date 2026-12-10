use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, FixedOffset};
use clap::Args;
use sai_core::{
    errors::SaiError,
    paper::{
        events::{EventKind, NonFillReason, Order, OrderType, Side},
        state::fold,
    },
};
use serde_json::{Value, json};

use super::{
    PaperCtx,
    account::{
        display, distance, marks, output, render_price_error, rows, run_events, text,
        trigger_above_mark,
    },
};

#[derive(Args)]
pub(crate) struct OrdersArgs {
    /// Include completed and cancelled entry orders from this run.
    #[arg(long)]
    pub(crate) all: bool,
}

#[derive(Args)]
pub(crate) struct FillsArgs {
    /// Include outcomes at or after this RFC 3339 timestamp.
    #[arg(long)]
    pub(crate) since: Option<DateTime<FixedOffset>>,
    /// Include only this market.
    #[arg(long)]
    pub(crate) market: Option<String>,
}

pub(crate) fn orders(ctx: &PaperCtx, args: OrdersArgs) -> Result<Value, SaiError> {
    let events = ctx.read_events()?;
    let book = fold(&events);
    let run = book.current_run(&ctx.account);
    let snapshot = marks(ctx, run, true)?;
    let mut orders = Vec::new();
    if let Some(run) = run {
        let mut statuses = BTreeMap::new();
        if args.all {
            for event in run_events(&events, Some(run), &ctx.account) {
                match &event.kind {
                    EventKind::OrderPlaced(order) => {
                        statuses.insert(
                            order.order_id.as_str(),
                            (order, entry_status(order), Value::Null),
                        );
                    }
                    EventKind::OrderFilled { order_id, .. } => {
                        if let Some(row) = statuses.get_mut(order_id.as_str()) {
                            row.1 = "filled";
                        }
                    }
                    EventKind::OrderNotFilled {
                        order_id, reason, ..
                    } => {
                        if let Some(row) = statuses.get_mut(order_id.as_str()) {
                            row.1 = if *reason == NonFillReason::Cancelled {
                                "cancelled"
                            } else {
                                "not_filled"
                            };
                            row.2 = json!(reason);
                        }
                    }
                    EventKind::OrderCancelled { order_id } => {
                        if let Some(row) = statuses.get_mut(order_id.as_str()) {
                            row.1 = "cancelled";
                            row.2 = json!(NonFillReason::Cancelled);
                        }
                    }
                    EventKind::OrderRejected { order_id, code, .. } => {
                        if let Some(row) = statuses.get_mut(order_id.as_str()) {
                            row.1 = "rejected";
                            row.2 = json!(code);
                        }
                    }
                    _ => {}
                }
            }
        } else {
            statuses.extend(run.orders.values().map(|order| {
                (
                    order.order_id.as_str(),
                    (order, entry_status(order), Value::Null),
                )
            }));
        }
        orders.extend(statuses.into_values().map(|(order, status, reason)| {
            let mark = matches!(status, "resting" | "pending")
                .then(|| snapshot.get_order(order).map(|mark| mark.price))
                .flatten();
            let mut row = entry_order(order, mark);
            row["status"] = json!(status);
            row["reason"] = reason;
            row
        }));
        for position in run.positions.values() {
            let order = &position.order;
            let mark = snapshot.get_order(order).map(|mark| mark.price);
            let long = order.side == Side::Long;
            for (kind, trigger, up, armed_block) in [
                ("tp", order.tp, long, position.tp_armed_block),
                ("sl", order.sl, !long, position.sl_armed_block),
            ] {
                if let Some(trigger) = trigger {
                    orders.push(json!({
                        "positionId": position.id,
                        "market": order.market,
                        "side": order.side,
                        "type": kind,
                        "status": "armed",
                        "armedBlock": armed_block,
                        "triggerPrice": trigger,
                        "markPrice": mark,
                        "distancePercent": distance(mark, Some(trigger), up),
                    }));
                }
            }
        }
    }
    Ok(output(
        ctx,
        run,
        snapshot.with_error(json!({"orders": orders})),
    ))
}

pub(super) fn entry_status(order: &Order) -> &'static str {
    match order.order_type {
        OrderType::Market => "pending",
        OrderType::Limit | OrderType::Stop => "resting",
    }
}

fn entry_order(order: &Order, mark: Option<f64>) -> Value {
    json!({
        "orderId": order.order_id,
        "market": order.market,
        "side": order.side,
        "type": order.order_type,
        "placedBlock": order.placed_block,
        "armedBlock": order.trigger_price.map(|_| order.placed_block),
        "triggerPrice": order.trigger_price,
        "markPrice": mark,
        "distancePercent": distance(mark, order.trigger_price, trigger_above_mark(order)),
    })
}

pub(crate) fn fills(ctx: &PaperCtx, args: FillsArgs) -> Result<Value, SaiError> {
    let events = ctx.read_events()?;
    let book = fold(&events);
    let run = book.current_run(&ctx.account);
    let scope = || run_events(&events, run, &ctx.account);
    let explicit_non_fills: BTreeSet<_> = scope()
        .filter_map(|event| match &event.kind {
            EventKind::OrderNotFilled { order_id, .. } => Some(order_id.as_str()),
            _ => None,
        })
        .collect();
    let mut placed = BTreeMap::new();
    let mut fills = Vec::new();
    for event in scope() {
        let (id, mut row) = match &event.kind {
            EventKind::OrderPlaced(order) => {
                placed.insert(&order.order_id, order);
                continue;
            }
            EventKind::OrderFilled {
                order_id,
                position_id,
                price,
                block,
                fee_usd,
                fill_slippage_usd,
            } => (
                order_id,
                json!({
                    "status": "filled",
                    "positionId": position_id,
                    "fillPrice": price,
                    "fillSlippageUsd": fill_slippage_usd,
                    "feeUsd": fee_usd,
                    "block": block,
                    "reason": null,
                }),
            ),
            EventKind::OrderNotFilled {
                order_id,
                reason,
                block,
            } => (order_id, non_fill(*reason, *block)),
            EventKind::OrderCancelled { order_id }
                if !explicit_non_fills.contains(order_id.as_str()) =>
            {
                (order_id, non_fill(NonFillReason::Cancelled, None))
            }
            _ => continue,
        };
        let order = placed.get(id);
        let market = order.map(|order| order.market.as_str());
        if args
            .market
            .as_ref()
            .is_some_and(|filter| market.is_none_or(|market| !market.eq_ignore_ascii_case(filter)))
            || args.since.is_some_and(|since| {
                super::account::timestamp(&event.ts).is_none_or(|ts| ts < since)
            })
        {
            continue;
        }
        row["orderId"] = json!(id);
        row["ts"] = json!(event.ts);
        row["market"] = json!(market);
        row["referencePrice"] = json!(order.map(|order| order.reference_price));
        fills.push(row);
    }
    fills.reverse();
    Ok(output(ctx, run, json!({"fills": fills})))
}

fn non_fill(reason: NonFillReason, block: Option<u64>) -> Value {
    json!({
        "status": "not_filled",
        "positionId": null,
        "fillPrice": null,
        "fillSlippageUsd": null,
        "feeUsd": null,
        "block": block,
        "reason": reason,
    })
}

pub(crate) fn render(value: &Value) {
    render_price_error(value);
    render_orders(&value["orders"], "Paper orders");
}

pub(crate) fn render_orders(value: &Value, heading: &str) {
    println!("{heading}");
    for row in rows(value) {
        let id = row["orderId"]
            .as_str()
            .or_else(|| row["positionId"].as_str())
            .or_else(|| row["id"].as_str())
            .unwrap_or("-");
        let order_type = row["type"]
            .as_str()
            .unwrap_or_else(|| text(&row["orderType"]));
        println!(
            "  {id} {} {} {order_type} {}  Trigger {}  Distance {}%  Armed block {}",
            text(&row["market"]),
            text(&row["side"]),
            text(&row["status"]),
            display(row.get("triggerPrice").unwrap_or(&row["triggerPriceUsd"])),
            display(&row["distancePercent"]),
            display(&row["armedBlock"]),
        );
    }
}

pub(crate) fn render_fills(value: &Value) {
    println!("Paper fills");
    for row in rows(&value["fills"]) {
        println!(
            "  {} {} {}  Reference {}  Fill {}  Slippage {} USD  Fee {} USD  Block {}  {}",
            text(&row["orderId"]),
            text(&row["market"]),
            text(&row["status"]),
            display(&row["referencePrice"]),
            display(&row["fillPrice"]),
            display(&row["fillSlippageUsd"]),
            display(&row["feeUsd"]),
            display(&row["block"]),
            text(&row["reason"]),
        );
    }
}
