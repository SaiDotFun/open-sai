use clap::{Args};
use sai_core::errors::SaiError;
use serde_json::Value;

use super::{PaperCtx, not_built};

#[derive(Args)]
pub(crate) struct ReplayArgs {
    #[arg(long)]
    pub tape: String,
    #[arg(long)]
    pub relay_delay: Option<u64>,
}

pub(crate) fn run(_ctx: &PaperCtx, _args: ReplayArgs) -> Result<Value, SaiError> {
    not_built("replay")
}
