use clap::{Subcommand};
use sai_core::errors::SaiError;
use serde_json::Value;

use super::{PaperCtx, not_built};

#[derive(Subcommand)]
pub(crate) enum EngineCommand {
    Run,
    Start,
    Stop,
    Status,
    Logs,
}

#[derive(Subcommand)]
pub(crate) enum TapeCommand {
    Record,
    List,
}

pub(crate) fn engine(_ctx: &PaperCtx, _args: EngineCommand) -> Result<Value, SaiError> {
    not_built("engine")
}

pub(crate) fn tape(_ctx: &PaperCtx, _args: TapeCommand) -> Result<Value, SaiError> {
    not_built("tape")
}
