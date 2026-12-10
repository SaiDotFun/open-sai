use clap::{Subcommand};
use sai_core::errors::SaiError;
use serde_json::Value;

use super::{PaperCtx, not_built};

#[derive(Subcommand)]
pub(crate) enum IntentCommand {
    Local {
        addr: Option<String>,
    },
    Status {
        addr: Option<String>,
        #[arg(long)]
        key: Option<String>,
    },
    Wait {
        #[arg(value_name = "KEY")]
        identity: String,
        #[arg(long, conflicts_with = "key")]
        addr: Option<String>,
        #[arg(long)]
        key: Option<String>,
        #[arg(long, default_value_t = sai_core::wait::DEFAULT_TIMEOUT.to_string(), allow_hyphen_values = true)]
        timeout: String,
    },
}

pub(crate) fn run(_ctx: &PaperCtx, _args: IntentCommand) -> Result<Value, SaiError> {
    not_built("intent")
}
