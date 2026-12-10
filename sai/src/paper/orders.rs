use clap::{Args};
use sai_core::errors::SaiError;
use serde_json::Value;

use super::{PaperCtx, not_built};

#[derive(Args)]
pub(crate) struct OrdersArgs {}

#[derive(Args)]
pub(crate) struct FillsArgs {}

pub(crate) fn orders(_ctx: &PaperCtx, _args: OrdersArgs) -> Result<Value, SaiError> {
    not_built("orders")
}

pub(crate) fn fills(_ctx: &PaperCtx, _args: FillsArgs) -> Result<Value, SaiError> {
    not_built("fills")
}
