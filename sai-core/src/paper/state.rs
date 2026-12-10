use std::collections::BTreeMap;

use super::events::{Close, Event, Order, RunSource};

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
    pub open_fee_usd: f64,
    pub fill_slippage_usd: f64,
    pub armed_block: u64,
}

#[derive(Clone, Debug)]
pub struct ClosedPosition {
    pub position: Position,
    pub close: Close,
    pub closed_at: String,
}

impl PaperBook {
    pub fn current_run(&self, account: &str) -> Option<&Run> {
        let account = self.accounts.get(account)?;
        account.runs.get(account.current_run_id.as_ref()?)
    }
}

impl Run {
    pub fn margin_in_use_usd(&self) -> f64 {
        self.positions.values().map(|p| p.order.collateral_usd).sum::<f64>()
            + self.orders.values().map(|o| o.collateral_usd).sum::<f64>()
    }

    pub fn available_usd(&self) -> f64 {
        self.balance_usd - self.margin_in_use_usd()
    }
}

pub fn fold(_events: &[Event]) -> PaperBook {
    PaperBook::default()
}
