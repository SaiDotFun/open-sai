use clap::{Args, Subcommand, ValueEnum};
use sai_core::errors::SaiError;
use serde_json::Value;

use super::{PaperCtx, not_built};

#[derive(Subcommand)]
pub(crate) enum TradeCommand {
    /// Open a market, limit, or stop order.
    Open(OpenArgs),
    /// Close an open position or cancel a resting order.
    Close(CloseArgs),
    /// Cancel a resting order.
    Cancel(TradeArgs),
    /// Reduce an open position by a whole percentage.
    PartialClose(PartialCloseArgs),
    /// Set or clear take-profit and stop-loss prices.
    Tpsl(TpslArgs),
    /// Set target leverage.
    Leverage(LeverageArgs),
    /// Add or remove margin.
    Margin(MarginArgs),
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Side {
    Long,
    Short,
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum OrderType {
    Market,
    Limit,
    Stop,
}

#[derive(Args)]
pub(crate) struct OpenArgs {
    #[arg(long, allow_negative_numbers = true)]
    pub market: String,
    #[arg(long)]
    pub side: Side,
    #[arg(long = "type")]
    pub order_type: OrderType,
    #[arg(long, allow_negative_numbers = true)]
    pub amount: String,
    #[arg(long, allow_negative_numbers = true)]
    pub leverage: String,
    #[arg(long, allow_negative_numbers = true)]
    pub price: Option<String>,
    #[arg(long, allow_negative_numbers = true)]
    pub slippage: String,
    #[arg(long, allow_negative_numbers = true)]
    pub take_profit: Option<String>,
    #[arg(long, allow_negative_numbers = true)]
    pub stop_loss: Option<String>,
    #[command(flatten)]
    pub options: SubmitArgs,
}

#[derive(Args)]
pub(crate) struct SubmitArgs {
    /// Record why you placed the paper trade.
    #[arg(long)]
    pub reason: Option<String>,
    /// Wait up to 60 seconds for the paper intent outcome.
    #[arg(long)]
    pub wait: bool,
}

#[derive(Args)]
pub(crate) struct TradeArgs {
    #[arg(allow_negative_numbers = true)]
    pub trade_id: String,
    #[command(flatten)]
    pub options: SubmitArgs,
}

#[derive(Args)]
pub(crate) struct CloseArgs {
    #[command(flatten)]
    pub trade: TradeArgs,
    #[arg(long)]
    pub cancel_order: bool,
}

#[derive(Args)]
pub(crate) struct PartialCloseArgs {
    #[command(flatten)]
    pub trade: TradeArgs,
    #[arg(long)]
    pub lcd_endpoint: Option<String>,
    #[arg(long, allow_negative_numbers = true)]
    pub percent: String,
}

#[derive(Args)]
pub(crate) struct TpslArgs {
    #[command(flatten)]
    pub trade: TradeArgs,
    #[arg(long, allow_negative_numbers = true)]
    pub take_profit: Option<String>,
    #[arg(long, allow_negative_numbers = true)]
    pub stop_loss: Option<String>,
    #[arg(long)]
    pub clear_take_profit: bool,
    #[arg(long)]
    pub clear_stop_loss: bool,
}

#[derive(Args)]
pub(crate) struct LeverageArgs {
    #[command(flatten)]
    pub trade: TradeArgs,
    #[arg(long, allow_negative_numbers = true)]
    pub leverage: String,
}

#[derive(Args)]
pub(crate) struct MarginArgs {
    #[command(flatten)]
    pub trade: TradeArgs,
    #[arg(long)]
    pub lcd_endpoint: Option<String>,
    #[arg(long)]
    pub direction: String,
    #[arg(long, allow_negative_numbers = true)]
    pub amount: String,
    #[arg(long, allow_negative_numbers = true)]
    pub max_collateral_usd: Option<String>,
}

pub(crate) fn run(_ctx: &PaperCtx, _args: TradeCommand) -> Result<Value, SaiError> {
    not_built("trade")
}

#[cfg(test)]
mod flag_tests;
