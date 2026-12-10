use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Number, Value};
use std::io;

pub const VERSION: u64 = 1;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub v: u64,
    pub ts: String,
    pub account: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub run_id: String,
    pub origin: Origin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<MutationIntent>,
    #[serde(flatten)]
    pub kind: EventKind,
}

impl Event {
    pub fn new(account: &str, run_id: &str, origin: Origin, kind: EventKind) -> Self {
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

pub(super) fn decode(
    line: &[u8],
    warn_unknown: impl FnOnce(&str),
) -> io::Result<(Option<Event>, Option<usize>)> {
    #[derive(Deserialize)]
    struct Header {
        v: u64,
        kind: String,
        #[serde(rename = "batchSize")]
        batch_size: Option<usize>,
    }

    let header: Header = serde_json::from_slice(line)?;
    if header.v != VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "unsupported paper journal version {} (expected {VERSION})",
                header.v
            ),
        ));
    }
    let event: Event = serde_json::from_slice(line)?;
    chrono::DateTime::parse_from_rfc3339(&event.ts).map_err(io::Error::other)?;
    if event.run_id.is_empty()
        && !matches!(
            (&event.origin, &event.kind),
            (Origin::Engine, EventKind::Gap { .. })
        )
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing paper journal runId",
        ));
    }
    if matches!(event.kind, EventKind::Unknown) {
        warn_unknown(&header.kind);
        Ok((None, header.batch_size))
    } else {
        Ok((Some(event), header.batch_size))
    }
}

// Serde's tagged enums buffer fields before decoding the selected variant.
// serde_json represents buffered decimals as Numbers with arbitrary_precision.
fn decimal<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    finite(Number::deserialize(deserializer)?)
}

fn optional_decimal<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    Option::<Number>::deserialize(deserializer)?
        .map(finite)
        .transpose()
}

fn finite<E: de::Error>(number: Number) -> Result<f64, E> {
    number
        .as_f64()
        .ok_or_else(|| E::custom("expected a finite number"))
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
    InvalidTpSl,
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
    /// Base token symbol or a USDC trade market ID written as a string.
    pub market: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_id: Option<u64>,
    pub side: Side,
    #[serde(rename = "type")]
    pub order_type: OrderType,
    #[serde(deserialize_with = "decimal")]
    pub collateral_usd: f64,
    #[serde(deserialize_with = "decimal")]
    pub leverage: f64,
    #[serde(default, deserialize_with = "optional_decimal")]
    pub trigger_price: Option<f64>,
    #[serde(deserialize_with = "decimal")]
    pub slippage_pct: f64,
    #[serde(default, deserialize_with = "optional_decimal")]
    pub tp: Option<f64>,
    /// The requested market-order TP before clamping to the reference price.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_decimal"
    )]
    pub requested_tp: Option<f64>,
    #[serde(default, deserialize_with = "optional_decimal")]
    pub sl: Option<f64>,
    #[serde(deserialize_with = "decimal")]
    pub reference_price: f64,
    pub placed_block: u64,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Close {
    pub position_id: String,
    #[serde(deserialize_with = "decimal")]
    pub price: f64,
    pub block: u64,
    pub close_type: CloseType,
    #[serde(deserialize_with = "decimal")]
    pub collateral_usd: f64,
    #[serde(deserialize_with = "decimal")]
    pub pnl_usd: f64,
    #[serde(deserialize_with = "decimal")]
    pub fee_usd: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TakeProfitUpdate {
    #[serde(deserialize_with = "decimal")]
    pub price: f64,
    pub armed_block: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum EventKind {
    RunStarted {
        #[serde(deserialize_with = "decimal")]
        capital_usd: f64,
        relay_delay_blocks: u64,
        source: RunSource,
    },
    RunEnded,
    Funded {
        #[serde(deserialize_with = "decimal")]
        amount_usd: f64,
    },
    Withdrawn {
        #[serde(deserialize_with = "decimal")]
        amount_usd: f64,
    },
    OrderPlaced(Order),
    OrderFilled {
        order_id: String,
        position_id: String,
        #[serde(deserialize_with = "decimal")]
        price: f64,
        block: u64,
        #[serde(deserialize_with = "decimal")]
        fee_usd: f64,
        #[serde(deserialize_with = "decimal")]
        fill_slippage_usd: f64,
    },
    OrderNotFilled {
        order_id: String,
        reason: NonFillReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        block: Option<u64>,
    },
    OrderCancelled {
        order_id: String,
    },
    OrderRejected {
        order_id: String,
        code: String,
        message: String,
    },
    CloseRequested {
        position_id: String,
        percent: u8,
    },
    CloseNotFilled {
        position_id: String,
        reason: NonFillReason,
        block: u64,
    },
    PositionClosed(Close),
    PositionPartiallyClosed(Close),
    TpslChanged {
        position_id: String,
        #[serde(default, deserialize_with = "optional_decimal")]
        tp: Option<f64>,
        #[serde(default, deserialize_with = "optional_decimal")]
        sl: Option<f64>,
        armed_block: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tp_armed_block: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sl_armed_block: Option<u64>,
    },
    LeverageChanged {
        position_id: String,
        #[serde(deserialize_with = "decimal")]
        leverage: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tp_update: Option<TakeProfitUpdate>,
    },
    MarginChanged {
        position_id: String,
        #[serde(deserialize_with = "decimal")]
        collateral_usd: f64,
        #[serde(
            default,
            deserialize_with = "optional_decimal",
            skip_serializing_if = "Option::is_none"
        )]
        leverage: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tp_update: Option<TakeProfitUpdate>,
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
