use clap::{Subcommand};
use sai_core::errors::SaiError;
use serde_json::Value;

use super::{PaperCtx, not_built};

#[derive(Subcommand)]
pub(crate) enum AccountCommand {
    Overview {
        #[arg(long = "as", value_name = "ADDR")]
        addr: Option<String>,
    },
    Positions {
        addr: Option<String>,
    },
    Balances {
        addr: Option<String>,
        #[arg(long)]
        ws_endpoint: Option<String>,
    },
    History {
        addr: Option<String>,
    },
}

pub(crate) fn run(_ctx: &PaperCtx, _args: AccountCommand) -> Result<Value, SaiError> {
    not_built("account")
}
