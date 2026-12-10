use clap::{Args, ValueEnum};
use sai_core::errors::SaiError;
use serde_json::Value;

use super::{PaperCtx, not_built};

#[derive(Args)]
pub(crate) struct WindowArgs {
    #[arg(long)]
    pub since: Option<String>,
    #[arg(long)]
    pub until: Option<String>,
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum GroupBy {
    Market,
    Day,
    Position,
}

#[derive(Args)]
pub(crate) struct PnlArgs {
    #[arg(long)]
    pub by: Option<GroupBy>,
    #[command(flatten)]
    pub window: WindowArgs,
}

#[derive(Args)]
pub(crate) struct EquityArgs {
    #[arg(long)]
    pub interval: Option<String>,
    #[command(flatten)]
    pub window: WindowArgs,
}

#[derive(Args)]
pub(crate) struct CompareArgs {
    #[arg(required = true, num_args = 2..)]
    pub runs: Vec<String>,
    #[command(flatten)]
    pub window: WindowArgs,
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum ExportFormat {
    Jsonl,
    Csv,
}

#[derive(Args)]
pub(crate) struct ExportArgs {
    #[arg(long, value_enum, default_value = "jsonl")]
    pub format: ExportFormat,
    #[command(flatten)]
    pub window: WindowArgs,
}

pub(crate) fn pnl(_ctx: &PaperCtx, _args: PnlArgs) -> Result<Value, SaiError> {
    not_built("pnl")
}

pub(crate) fn equity(_ctx: &PaperCtx, _args: EquityArgs) -> Result<Value, SaiError> {
    not_built("equity")
}

pub(crate) fn stats(_ctx: &PaperCtx, _args: WindowArgs) -> Result<Value, SaiError> {
    not_built("stats")
}

pub(crate) fn compare(_ctx: &PaperCtx, _args: CompareArgs) -> Result<Value, SaiError> {
    not_built("compare")
}

pub(crate) fn export(_ctx: &PaperCtx, _args: ExportArgs) -> Result<Value, SaiError> {
    not_built("export")
}

pub(crate) fn verify(_ctx: &PaperCtx, _args: WindowArgs) -> Result<Value, SaiError> {
    not_built("verify")
}
