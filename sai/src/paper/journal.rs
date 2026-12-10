use clap::{Args};
use sai_core::errors::SaiError;
use serde_json::Value;

use super::{PaperCtx, not_built};

#[derive(Args)]
pub(crate) struct JournalArgs {
    /// Include events from every run for this account.
    #[arg(long, conflicts_with = "run")]
    pub all_runs: bool,
    /// Select a historical run.
    #[arg(long)]
    pub run: Option<String>,
}

pub(crate) fn run(_ctx: &PaperCtx, _args: JournalArgs) -> Result<Value, SaiError> {
    not_built("journal")
}
