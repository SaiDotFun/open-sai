//! Paper order validation and settlement for a single oracle write.

#[cfg(test)]
mod tests;

use chrono::DateTime;
use std::collections::BTreeMap;

use bigdecimal::BigDecimal;

use crate::{
    errors::{Code, SaiError},
    trade::estimates::{paper_liquidation_fee, paper_liquidation_price},
};

pub use crate::trade::estimates::RuleParams;

pub const MAX_PROFIT_MULTIPLE: f64 = 9.0;

use super::{
    engine::PriceWrite,
    events::{
        Close, CloseType, Event, EventKind, NonFillReason, Order, OrderType, Origin, Side, VERSION,
    },
    state::{PaperBook, Position, Run, usd, usd_display},
};

pub fn validate_order(run: &Run, order: &Order, params: &RuleParams) -> Result<(), SaiError> {
    if !(params.min_leverage..=params.max_leverage).contains(&order.leverage) {
        return Err(invalid("Leverage is outside the market limits"));
    }
    if !positive(order.collateral_usd) || order.collateral_usd < params.min_collateral_usd {
        return Err(invalid("Collateral is below the market minimum"));
    }
    if order.collateral_usd > run.available_usd() {
        return Err(invalid("Insufficient free paper balance"));
    }
    if !positive(order.reference_price) {
        return Err(invalid("Reference price must be positive"));
    }
    if !(0.0..=100.0).contains(&order.slippage_pct) {
        return Err(invalid("Slippage must be between 0 and 100 percent"));
    }
    let entry = match order.order_type {
        OrderType::Market => order.reference_price,
        OrderType::Limit | OrderType::Stop => order
            .trigger_price
            .filter(|price| positive(*price))
            .ok_or_else(|| invalid("Limit and stop orders require a positive trigger price"))?,
    };
    validate_tpsl(order.side, entry, order.tp, order.sl)?;
    open_fee(order, params)
        .map(|_| ())
        .ok_or_else(|| invalid("Opening fees must leave positive collateral"))
}

pub fn validate_tpsl(
    side: Side,
    price: f64,
    tp: Option<f64>,
    sl: Option<f64>,
) -> Result<(), SaiError> {
    if !positive(price) {
        return Err(invalid("Reference price must be positive"));
    }
    let long = side == Side::Long;
    if let Some(tp) = tp
        && (!positive(tp) || if long { tp <= price } else { tp >= price })
    {
        return Err(invalid("Take-profit is on the wrong side of the price"));
    }
    if let Some(sl) = sl
        && (!positive(sl) || if long { sl >= price } else { sl <= price })
    {
        return Err(invalid("Stop-loss is on the wrong side of the price"));
    }
    Ok(())
}

pub fn capped_take_profit(side: Side, entry: f64, leverage: f64, price: f64) -> f64 {
    let distance = entry * MAX_PROFIT_MULTIPLE / leverage;
    match side {
        Side::Long => price.min(entry + distance),
        Side::Short => price.max(entry - distance),
    }
}

/// Cap an attached TP after validating the order's entry price and leverage.
pub fn cap_attached_take_profit(order: &mut Order) {
    if let Some(price) = order.tp {
        let entry = match order.order_type {
            OrderType::Market => {
                order.requested_tp = Some(price);
                order.reference_price
            }
            OrderType::Limit | OrderType::Stop => {
                order.trigger_price.unwrap_or(order.reference_price)
            }
        };
        order.tp = Some(capped_take_profit(order.side, entry, order.leverage, price));
    }
}

pub(super) fn take_profit_at_fill(order: &Order, price: f64) -> Option<f64> {
    order
        .requested_tp
        .map(|tp| capped_take_profit(order.side, price, order.leverage, tp))
        .or(order.tp)
}

pub fn validate_position_change(
    position: &Position,
    price: f64,
    params: &RuleParams,
) -> Result<(), SaiError> {
    if !(params.min_leverage..=params.max_leverage).contains(&position.order.leverage) {
        return Err(invalid("Leverage is outside the market limits"));
    }
    let liquidation = liquidation_price(position)
        .ok_or_else(|| invalid("Cannot calculate the resulting liquidation price"))?;
    if crossed(price, liquidation, position.order.side == Side::Short) {
        return Err(invalid(
            "The position change would put the position at or past liquidation",
        ));
    }
    Ok(())
}

fn invalid(message: &str) -> SaiError {
    SaiError::new(Code::InvalidRequest, message)
}

fn positive(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

/// In-flight crossings for an oracle stream. Keep this between writes even
/// when refolding the journal. Replay the tape in order to rebuild it.
#[derive(Debug, Default)]
pub struct TriggerState {
    markets: BTreeMap<(String, Option<u64>), Crossings>,
}

type Crossings = BTreeMap<(String, String, String, TriggerKind), Crossing>;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum TriggerKind {
    Entry,
    Tp,
    Sl,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Trigger {
    price: f64,
    above: bool,
    armed_block: u64,
}

#[derive(Debug)]
struct Crossing {
    trigger: Trigger,
    first_block: u64,
}

struct PriceStep<'a> {
    write: &'a PriceWrite,
    previous: Crossings,
    pending: Crossings,
}

impl PriceStep<'_> {
    fn confirmed(
        &mut self,
        account: &str,
        run: &Run,
        id: &str,
        kind: TriggerKind,
        trigger: Trigger,
    ) -> bool {
        let block = self.write.block;
        if block < trigger.armed_block
            || (block == trigger.armed_block && kind != TriggerKind::Entry)
            || !crossed(self.write.price, trigger.price, trigger.above)
        {
            return false;
        }
        let key = (account.into(), run.id.clone(), id.into(), kind);
        let first_block = self
            .previous
            .get(&key)
            .filter(|crossing| crossing.trigger == trigger)
            .map_or(block, |crossing| crossing.first_block);
        // The caller can retry the same write if appending the fill fails.
        self.pending.insert(
            key,
            Crossing {
                trigger,
                first_block,
            },
        );
        block.saturating_sub(first_block) >= run.relay_delay_blocks
    }
}

/// Evaluate one market's write against the current runs. Apply the returned
/// events before evaluating the next write. Pass writes in block order.
pub fn on_price(
    book: &PaperBook,
    write: &PriceWrite,
    params: &RuleParams,
    triggers: &mut TriggerState,
) -> Vec<Event> {
    on_market_price(book, write, params, triggers, None, true)
}

/// Settle a resolved market. Legacy symbol-only orders use the first market for the token.
pub fn on_market_price(
    book: &PaperBook,
    write: &PriceWrite,
    params: &RuleParams,
    triggers: &mut TriggerState,
    market_id: Option<u64>,
    include_legacy: bool,
) -> Vec<Event> {
    if !positive(write.price) {
        return Vec::new();
    }
    let market_key = (write.market.clone(), market_id);
    let oracle_time = (!write.oracle_time_unknown)
        .then(|| DateTime::parse_from_rfc3339(&write.ts).ok())
        .flatten()
        .filter(|time| time.timestamp() > 0);
    let predates_placement = |placed_at| {
        oracle_time
            .as_ref()
            .zip(placed_at)
            .is_some_and(|(write, placement)| write < placement)
    };
    let matches_market = |order: &Order| match (market_id, order.market_id) {
        (Some(id), Some(order_id)) => id == order_id,
        (Some(id), None) => {
            order.market.parse::<u64>() == Ok(id)
                || (include_legacy && order.market.eq_ignore_ascii_case(&write.market))
        }
        (None, _) => order.market == write.market,
    };
    let mut step = PriceStep {
        write,
        previous: triggers.markets.remove(&market_key).unwrap_or_default(),
        pending: BTreeMap::new(),
    };
    let mut liquidations = Vec::new();
    let mut entries = Vec::new();
    let mut exits = Vec::new();
    let mut user_closes = Vec::new();
    let mut markets = Vec::new();
    for account in book.accounts.keys() {
        let Some(run) = book
            .current_run(account)
            .filter(|run| run.ended_at.is_none())
        else {
            continue;
        };
        let event = |kind| Event {
            v: VERSION,
            ts: write.ts.clone(),
            account: account.clone(),
            run_id: run.id.clone(),
            origin: Origin::Engine,
            intent: None,
            kind,
        };
        let close_failed = |position_id: &str, reason: NonFillReason| {
            run.pending_closes.get(position_id).map(|request| {
                let mut outcome = event(EventKind::CloseNotFilled {
                    position_id: position_id.into(),
                    reason,
                    block: write.block,
                });
                outcome.intent = Some(request.intent.clone());
                outcome
            })
        };
        for position in run.positions.values().filter(|position| {
            matches_market(&position.order) && write.block >= position.opened_block
        }) {
            let short = position.order.side == Side::Short;
            if liquidation_price(position).is_some_and(|price| crossed(write.price, price, short)) {
                if let Some(close) = close_position(position, write, CloseType::Liquidation, params)
                {
                    liquidations.push(event(EventKind::PositionClosed(close)));
                    liquidations.extend(close_failed(&position.id, NonFillReason::Liquidated));
                }
                continue;
            }
            let mut triggered_exit = None;
            for (kind, close_type, price, above, armed_block) in [
                (
                    TriggerKind::Tp,
                    CloseType::Tp,
                    position.order.tp,
                    !short,
                    position.tp_armed_block,
                ),
                (
                    TriggerKind::Sl,
                    CloseType::Sl,
                    position.order.sl,
                    short,
                    position.sl_armed_block,
                ),
            ] {
                let Some(price) = price else { continue };
                let trigger = Trigger {
                    price,
                    above,
                    armed_block,
                };
                if step.confirmed(account, run, &position.id, kind, trigger)
                    && let Some(close) = close_at(position, price, write.block, close_type, params)
                {
                    triggered_exit = Some(close);
                    break;
                }
            }
            if let Some(close) = triggered_exit {
                exits.push(event(EventKind::PositionClosed(close)));
                exits.extend(close_failed(&position.id, NonFillReason::Cancelled));
                continue;
            }
            if let Some(request) = run.pending_closes.get(&position.id)
                && write.block
                    > request
                        .intent
                        .placed_block
                        .saturating_add(run.relay_delay_blocks)
                && !predates_placement(request.placed_at.as_ref())
            {
                let mut closing = position.clone();
                let fraction = f64::from(request.percent) / 100.0;
                closing.order.collateral_usd *= fraction;
                closing.open_fee_usd *= fraction;
                if let Some(close) = close_position(&closing, write, CloseType::User, params) {
                    let kind = if request.percent == 100 {
                        EventKind::PositionClosed(close)
                    } else {
                        EventKind::PositionPartiallyClosed(close)
                    };
                    let mut outcome = event(kind);
                    outcome.intent = Some(request.intent.clone());
                    user_closes.push(outcome);
                } else {
                    user_closes.extend(close_failed(&position.id, NonFillReason::Expired));
                }
            }
        }
        for order in run.orders.values().filter(|order| {
            matches_market(order) && !predates_placement(run.order_placed_at.get(&order.order_id))
        }) {
            if oracle_time.is_none() && write.block <= order.placed_block {
                continue;
            }
            let long = order.side == Side::Long;
            let valid_tpsl = |entry| {
                validate_tpsl(
                    order.side,
                    write.price,
                    take_profit_at_fill(order, entry),
                    order.sl,
                )
                .is_ok()
            };
            match order.order_type {
                OrderType::Market => {
                    if write.block <= order.placed_block.saturating_add(run.relay_delay_blocks) {
                        continue;
                    }
                    let reason = if exceeds_slippage(order, write.price) {
                        Some(NonFillReason::Slippage)
                    } else if !valid_tpsl(write.price) {
                        Some(NonFillReason::InvalidTpSl)
                    } else {
                        None
                    };
                    if let Some(reason) = reason {
                        markets.push(event(EventKind::OrderNotFilled {
                            order_id: order.order_id.clone(),
                            reason,
                            block: Some(write.block),
                        }));
                    } else if let Some(fill) = fill(order, write.price, write.block, params) {
                        markets.push(event(fill));
                    }
                }
                OrderType::Limit | OrderType::Stop => {
                    let Some(price) = order.trigger_price else {
                        continue;
                    };
                    // Omit the crossing from the next step while the order stays resting.
                    if !valid_tpsl(price) {
                        continue;
                    }
                    let trigger = Trigger {
                        price,
                        above: (order.order_type == OrderType::Stop) == long,
                        armed_block: order.placed_block,
                    };
                    if step.confirmed(account, run, &order.order_id, TriggerKind::Entry, trigger)
                        && let Some(fill) = fill(order, price, write.block, params)
                    {
                        entries.push(event(fill));
                    }
                }
            }
        }
    }
    if !step.pending.is_empty() {
        triggers.markets.insert(market_key, step.pending);
    }
    [liquidations, entries, exits, user_closes, markets]
        .into_iter()
        .flatten()
        .collect()
}

fn exceeds_slippage(order: &Order, price: f64) -> bool {
    let percent: BigDecimal = order
        .slippage_pct
        .to_string()
        .parse()
        .expect("finite slippage");
    let hundred = BigDecimal::from(100);
    let mark = usd(price) * &hundred;
    let reference = usd(order.reference_price);
    match order.side {
        Side::Long => mark > reference * (hundred + percent),
        Side::Short => mark < reference * (hundred - percent),
    }
}

fn crossed(price: f64, trigger: f64, above: bool) -> bool {
    if above {
        price >= trigger
    } else {
        price <= trigger
    }
}

fn open_fee(order: &Order, params: &RuleParams) -> Option<f64> {
    let fee = params.fee(
        order.collateral_usd,
        order.leverage,
        true,
        order.order_type != OrderType::Market,
    )?;
    (fee < order.collateral_usd).then_some(fee)
}

fn fill(order: &Order, price: f64, block: u64, params: &RuleParams) -> Option<EventKind> {
    let fill_slippage_usd = if order.order_type == OrderType::Market {
        let direction = if order.side == Side::Long { 1.0 } else { -1.0 };
        direction * (price - order.reference_price) / order.reference_price
            * order.collateral_usd
            * order.leverage
    } else {
        0.0
    };
    Some(EventKind::OrderFilled {
        order_id: order.order_id.clone(),
        position_id: order.order_id.clone(),
        price,
        block,
        fee_usd: open_fee(order, params)?,
        fill_slippage_usd,
    })
}

pub fn liquidation_price(position: &Position) -> Option<f64> {
    paper_liquidation_price(
        position.entry_price,
        position.order.side == Side::Long,
        position.order.collateral_usd,
        position.open_fee_usd,
        position.order.leverage,
    )
}

pub(super) fn remaining_collateral(position: &Position) -> f64 {
    (position.order.collateral_usd - position.open_fee_usd).max(0.0)
}

pub fn unrealized_pnl_usd(position: &Position, price: f64) -> f64 {
    let direction = if position.order.side == Side::Long {
        1.0
    } else {
        -1.0
    };
    direction * (price - position.entry_price) / position.entry_price
        * remaining_collateral(position)
        * position.order.leverage
}

/// Settle the entire position at the supplied mark. Triggered exits use
/// their trigger price through `on_price`.
pub fn close_position(
    position: &Position,
    write: &PriceWrite,
    close_type: CloseType,
    params: &RuleParams,
) -> Option<Close> {
    close_at(position, write.price, write.block, close_type, params)
}

fn close_at(
    position: &Position,
    price: f64,
    block: u64,
    close_type: CloseType,
    params: &RuleParams,
) -> Option<Close> {
    let (pnl, fee) = match close_type {
        CloseType::Liquidation => {
            let collateral = position.remaining_collateral();
            let fee = paper_liquidation_fee(usd_display(&collateral))?;
            // The journal debits the fee separately and liquidation pays zero.
            (usd_display(&(usd(fee) - collateral)), fee)
        }
        _ => {
            let collateral = remaining_collateral(position);
            let fee = params.fee(
                collateral,
                position.order.leverage,
                false,
                matches!(close_type, CloseType::Tp | CloseType::Sl),
            )?;
            let pnl = unrealized_pnl_usd(position, price)
                .min(MAX_PROFIT_MULTIPLE * collateral)
                .max(fee - collateral);
            (pnl, fee)
        }
    };
    Some(Close {
        position_id: position.id.clone(),
        price,
        block,
        close_type,
        collateral_usd: position.order.collateral_usd,
        pnl_usd: pnl,
        fee_usd: fee,
    })
}
