use clap::Args;
use sai_core::{
    errors::{Code, SaiError},
    paper::state::fold,
};
use serde_json::{Value, json};

use super::PaperCtx;

#[derive(Args)]
pub(crate) struct JournalArgs {
    /// Include events from every run for this account.
    #[arg(long, conflicts_with = "run")]
    pub all_runs: bool,
    /// Select a historical run.
    #[arg(long)]
    pub run: Option<String>,
}

pub(crate) fn run(ctx: &PaperCtx, args: JournalArgs) -> Result<Value, SaiError> {
    let events = ctx.read_events()?;
    let book = fold(&events);
    let account = book.accounts.get(&ctx.account);
    let run_id = if args.all_runs {
        None
    } else if let Some(requested) = args.run.as_deref() {
        if account.is_none_or(|account| !account.runs.contains_key(requested)) {
            return Err(SaiError::new(
                Code::InvalidRequest,
                "No matching paper run for this account.",
            ));
        }
        Some(requested)
    } else {
        account.and_then(|account| account.current_run_id.as_deref())
    };
    let selected: Vec<_> = events
        .iter()
        .filter(|event| {
            event.account == ctx.account && (args.all_runs || run_id == Some(event.run_id.as_str()))
        })
        .collect();
    Ok(ctx.output(json!({ "runId": run_id, "events": selected })))
}

pub(crate) fn render(value: &Value) {
    let events = value["events"].as_array().expect("paper events array");
    if events.is_empty() {
        println!(
            "No paper journal events for {}.",
            value["account"].as_str().unwrap_or_default()
        );
    }
    for event in events {
        println!("{event}");
    }
}
