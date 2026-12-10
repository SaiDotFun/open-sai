use std::collections::BTreeMap;

use bigdecimal::{BigDecimal, ToPrimitive};

use super::events::{Close, Event, EventKind, Order, RunSource};

#[derive(Clone, Debug, Default)]
pub struct PaperBook {
    pub accounts: BTreeMap<String, AccountBook>,
}

#[derive(Clone, Debug, Default)]
pub struct AccountBook {
    pub current_run_id: Option<String>,
    pub runs: BTreeMap<String, Run>,
}

#[derive(Clone, Debug)]
pub struct Run {
    pub id: String,
    pub source: RunSource,
    pub starting_capital_usd: f64,
    pub relay_delay_blocks: u64,
    pub started_at: String,
    pub ended_at: Option<String>,
    /// Cash balance including collateral committed to orders and positions.
    pub balance_usd: f64,
    cash: BigDecimal,
    pub positions: BTreeMap<String, Position>,
    pub orders: BTreeMap<String, Order>,
    pub closed_positions: Vec<ClosedPosition>,
}

#[derive(Clone, Debug)]
pub struct Position {
    pub id: String,
    pub order: Order,
    pub entry_price: f64,
    pub opened_block: u64,
    pub opened_at: String,
    /// Opening fee allocated to the remaining position collateral.
    pub open_fee_usd: f64,
    original_open_fee_usd: f64,
    partial_pnl: BigDecimal,
    partial_fees: BigDecimal,
    pub fill_slippage_usd: f64,
    pub armed_block: u64,
}

#[derive(Clone, Debug)]
pub struct ClosedPosition {
    pub position: Position,
    pub close: Close,
    pub closed_at: String,
    pub opening_fee_usd: f64,
    pub closing_fee_usd: f64,
    pub realized_pnl_usd: f64,
}

impl Position {
    pub fn collateral_usd(&self) -> f64 {
        usd_display(&self.remaining_collateral())
    }

    pub(super) fn remaining_collateral(&self) -> BigDecimal {
        (usd(self.order.collateral_usd) - usd(self.open_fee_usd)).max(BigDecimal::from(0))
    }

    fn apply_partial_close(&mut self, close: &Close) {
        let previous = usd(self.order.collateral_usd);
        let remaining = &previous - usd(close.collateral_usd);
        if previous > 0 {
            let remaining_for_fee = remaining
                .clone()
                .clamp(BigDecimal::from(0), previous.clone());
            let fee = usd(self.open_fee_usd) * remaining_for_fee / previous;
            self.open_fee_usd = usd_display(&fee);
        }
        self.order.collateral_usd = usd_display(&remaining);
        self.partial_pnl += usd(close.pnl_usd);
        self.partial_fees += usd(close.fee_usd);
    }
}

impl PaperBook {
    pub fn current_run(&self, account: &str) -> Option<&Run> {
        let account = self.accounts.get(account)?;
        account.runs.get(account.current_run_id.as_ref()?)
    }
}

impl Run {
    pub fn margin_in_use_usd(&self) -> f64 {
        usd_display(&self.margin_in_use())
    }

    pub fn available_usd(&self) -> f64 {
        self.cash_after(0.0).1
    }

    /// Calculate the balance and available cash after a signed USD adjustment.
    pub fn cash_after(&self, amount_usd: f64) -> (f64, f64) {
        let balance = &self.cash + usd(amount_usd);
        (
            usd_display(&balance),
            usd_display(&(balance - self.margin_in_use())),
        )
    }

    fn margin_in_use(&self) -> BigDecimal {
        self.positions
            .values()
            .map(Position::remaining_collateral)
            .chain(self.orders.values().map(|order| usd(order.collateral_usd)))
            .sum()
    }

    fn adjust_cash(&mut self, amount_usd: f64) {
        self.cash += usd(amount_usd);
        self.balance_usd = usd_display(&self.cash);
    }
}

pub(super) fn usd(value: f64) -> BigDecimal {
    // Use the decimal amount stored in JSON for ledger arithmetic.
    value.to_string().parse().expect("finite USD amount")
}

pub(super) fn usd_display(value: &BigDecimal) -> f64 {
    value
        .to_f64()
        .expect("decimal can be represented as a float")
}

pub fn fold(events: &[Event]) -> PaperBook {
    let mut book = PaperBook::default();
    fold_into(&mut book, events);
    book
}

pub(super) fn fold_into<'a>(book: &mut PaperBook, events: impl IntoIterator<Item = &'a Event>) {
    for event in events {
        if let EventKind::RunStarted {
            capital_usd,
            relay_delay_blocks,
            source,
        } = event.kind
        {
            let account = book.accounts.entry(event.account.clone()).or_default();
            if !account.runs.contains_key(&event.run_id) {
                account.current_run_id = Some(event.run_id.clone());
                account.runs.insert(
                    event.run_id.clone(),
                    Run {
                        id: event.run_id.clone(),
                        source,
                        starting_capital_usd: capital_usd,
                        relay_delay_blocks,
                        started_at: event.ts.clone(),
                        ended_at: None,
                        balance_usd: capital_usd,
                        cash: usd(capital_usd),
                        positions: BTreeMap::new(),
                        orders: BTreeMap::new(),
                        closed_positions: Vec::new(),
                    },
                );
            }
            continue;
        }

        let Some(account) = book.accounts.get_mut(&event.account) else {
            continue;
        };
        let Some(run) = account.runs.get_mut(&event.run_id) else {
            continue;
        };
        if run.ended_at.is_some() {
            continue;
        }
        if matches!(event.kind, EventKind::RunEnded) {
            run.ended_at = Some(event.ts.clone());
            if account.current_run_id.as_ref() == Some(&event.run_id) {
                account.current_run_id = None;
            }
        } else {
            run.apply(event);
        }
    }
}

impl Run {
    fn apply(&mut self, event: &Event) {
        match &event.kind {
            EventKind::Funded { amount_usd } => self.adjust_cash(*amount_usd),
            EventKind::Withdrawn { amount_usd } => self.adjust_cash(-amount_usd),
            EventKind::OrderPlaced(order) => {
                self.orders.insert(order.order_id.clone(), order.clone());
            }
            EventKind::OrderFilled {
                order_id,
                position_id,
                price,
                block,
                fee_usd,
                fill_slippage_usd,
            } => {
                if let Some(order) = self.orders.remove(order_id) {
                    self.adjust_cash(-fee_usd);
                    self.positions.insert(
                        position_id.clone(),
                        Position {
                            id: position_id.clone(),
                            order,
                            entry_price: *price,
                            opened_block: *block,
                            opened_at: event.ts.clone(),
                            open_fee_usd: *fee_usd,
                            original_open_fee_usd: *fee_usd,
                            partial_pnl: BigDecimal::from(0),
                            partial_fees: BigDecimal::from(0),
                            fill_slippage_usd: *fill_slippage_usd,
                            armed_block: *block,
                        },
                    );
                }
            }
            EventKind::OrderNotFilled { order_id, .. }
            | EventKind::OrderCancelled { order_id }
            | EventKind::OrderRejected { order_id, .. } => {
                self.orders.remove(order_id);
            }
            EventKind::PositionClosed(close) => {
                if let Some(position) = self.positions.remove(&close.position_id) {
                    self.adjust_cash(close.pnl_usd);
                    self.adjust_cash(-close.fee_usd);
                    self.closed_positions.push(ClosedPosition {
                        opening_fee_usd: position.original_open_fee_usd,
                        closing_fee_usd: usd_display(
                            &(&position.partial_fees + usd(close.fee_usd)),
                        ),
                        realized_pnl_usd: usd_display(
                            &(&position.partial_pnl + usd(close.pnl_usd)),
                        ),
                        position,
                        close: close.clone(),
                        closed_at: event.ts.clone(),
                    });
                }
            }
            EventKind::PositionPartiallyClosed(close) => {
                if let Some(position) = self.positions.get_mut(&close.position_id) {
                    position.apply_partial_close(close);
                    self.adjust_cash(close.pnl_usd);
                    self.adjust_cash(-close.fee_usd);
                }
            }
            EventKind::TpslChanged {
                position_id,
                tp,
                sl,
                armed_block,
            } => {
                if let Some(position) = self.positions.get_mut(position_id) {
                    position.order.tp = *tp;
                    position.order.sl = *sl;
                    position.armed_block = *armed_block;
                }
            }
            EventKind::LeverageChanged {
                position_id,
                leverage,
            } => {
                if let Some(position) = self.positions.get_mut(position_id) {
                    position.order.leverage = *leverage;
                }
            }
            EventKind::MarginChanged {
                position_id,
                collateral_usd,
            } => {
                if let Some(position) = self.positions.get_mut(position_id) {
                    position.order.collateral_usd = *collateral_usd;
                }
            }
            _ => {}
        }
    }
}
