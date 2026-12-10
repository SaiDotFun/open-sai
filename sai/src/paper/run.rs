use clap::{Args};
use sai_core::errors::SaiError;
use serde_json::Value;

use super::{PaperCtx, not_built};

#[derive(Args)]
pub(crate) struct StartArgs {
    /// Starting paper capital in USD.
    #[arg(long)]
    pub capital_usd: Option<f64>,
    /// Simulated delay in oracle blocks.
    #[arg(long)]
    pub relay_delay_blocks: Option<u64>,
}

#[derive(Args)]
pub(crate) struct AmountArgs {
    /// USD amount.
    pub amount: f64,
}

pub(crate) fn init(_ctx: &mut PaperCtx, _args: StartArgs) -> Result<Value, SaiError> {
    not_built("init")
}

pub(crate) fn reset(_ctx: &mut PaperCtx, _args: StartArgs) -> Result<Value, SaiError> {
    not_built("reset")
}

pub(crate) fn fund(_ctx: &PaperCtx, _args: AmountArgs) -> Result<Value, SaiError> {
    not_built("fund")
}

pub(crate) fn withdraw(_ctx: &PaperCtx, _args: AmountArgs) -> Result<Value, SaiError> {
    not_built("withdraw")
}

pub(crate) fn runs(_ctx: &PaperCtx) -> Result<Value, SaiError> {
    not_built("runs")
}
