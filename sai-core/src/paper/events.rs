use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const VERSION: u64 = 1;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub v: u64,
    pub ts: String,
    pub account: String,
    pub run_id: String,
    pub origin: Origin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<MutationIntent>,
    #[serde(flatten)]
    pub kind: EventKind,
}

impl Event {
    pub fn new(
        account: &str,
        run_id: &str,
        origin: Origin,
        kind: EventKind,
    ) -> Self {
        Self {
            v: VERSION,
            ts: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
            account: account.into(),
            run_id: run_id.into(),
            origin,
            intent: None,
            kind,
        }
    }
}

/// Correlates a CLI or MCP mutation and its receipt on the same journal line.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MutationIntent {
    pub intent_key: String,
    pub reference_price: f64,
    pub placed_block: u64,
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Cli,
    Mcp,
    Engine,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunSource {
    Init,
    Reset,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Long,
    Short,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderType {
    Market,
    Limit,
    Stop,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NonFillReason {
    Slippage,
    Expired,
    Liquidated,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseType {
    User,
    Tp,
    Sl,
    Liquidation,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Order {
    pub order_id: String,
    pub market: String,
    pub side: Side,
    #[serde(rename = "type")]
    pub order_type: OrderType,
    pub collateral_usd: f64,
    pub leverage: f64,
    pub trigger_price: Option<f64>,
    pub slippage_pct: f64,
    pub tp: Option<f64>,
    pub sl: Option<f64>,
    pub reference_price: f64,
    pub placed_block: u64,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Close {
    pub position_id: String,
    pub price: f64,
    pub block: u64,
    pub close_type: CloseType,
    pub collateral_usd: f64,
    pub pnl_usd: f64,
    pub fee_usd: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum EventKind {
    RunStarted {
        capital_usd: f64,
        relay_delay_blocks: u64,
        source: RunSource,
    },
    RunEnded,
    Funded {
        amount_usd: f64,
    },
    Withdrawn {
        amount_usd: f64,
    },
    OrderPlaced(Order),
    OrderFilled {
        order_id: String,
        position_id: String,
        price: f64,
        block: u64,
        fee_usd: f64,
        fill_slippage_usd: f64,
    },
    OrderNotFilled {
        order_id: String,
        reason: NonFillReason,
    },
    OrderCancelled {
        order_id: String,
    },
    OrderRejected {
        order_id: String,
        code: String,
        message: String,
    },
    PositionClosed(Close),
    PositionPartiallyClosed(Close),
    TpslChanged {
        position_id: String,
        tp: Option<f64>,
        sl: Option<f64>,
        armed_block: u64,
    },
    LeverageChanged {
        position_id: String,
        leverage: f64,
    },
    MarginChanged {
        position_id: String,
        collateral_usd: f64,
    },
    EngineStarted,
    EngineStopped,
    Gap {
        from_block: u64,
        to_block: u64,
        from_ts: String,
        to_ts: String,
    },
    Command {
        name: String,
        args: Value,
    },
    #[serde(other)]
    Unknown,
}
