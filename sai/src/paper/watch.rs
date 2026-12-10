use clap::{Args};
use sai_core::errors::SaiError;
use serde_json::Value;

use super::{PaperCtx, not_built};

#[derive(Args)]
pub(crate) struct WatchArgs {}

pub(crate) fn run(_ctx: &PaperCtx, _args: WatchArgs) -> Result<Value, SaiError> {
    not_built("watch")
}
