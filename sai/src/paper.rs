pub(crate) mod account;
pub(crate) mod engine;
pub(crate) mod intent;
pub(crate) mod journal;
pub(crate) mod orders;
pub(crate) mod replay;
pub(crate) mod report;
pub(crate) mod run;
pub(crate) mod trade;
pub(crate) mod view;
pub(crate) mod watch;

use clap::Subcommand;
use sai_core::{
    errors::{Code, ExitCode, SaiError},
    paper::{
        account::resolve,
        journal::{PaperPaths, read},
        state::fold,
    },
    settings::{Environment, Flags, Settings},
};
use serde_json::{Value, json};

#[derive(Subcommand)]
pub(crate) enum PaperCommand {
    /// Start a paper run.
    Init(run::StartArgs),
    /// Settle the current run and start another.
    Reset(run::StartArgs),
    /// Add cash to the current run.
    Fund(run::AmountArgs),
    /// Withdraw available cash from the current run.
    Withdraw(run::AmountArgs),
    /// List paper runs for the account.
    Runs,
    /// Show the account's paper journal.
    Journal(journal::JournalArgs),
    /// Manage paper trades.
    #[command(subcommand)]
    Trade(trade::TradeCommand),
    /// Inspect paper intent outcomes.
    #[command(subcommand)]
    Intent(intent::IntentCommand),
    /// Inspect a paper account.
    #[command(subcommand)]
    Account(account::AccountCommand),
    /// List resting orders.
    Orders(orders::OrdersArgs),
    /// List paper fills and non-fills.
    Fills(orders::FillsArgs),
    /// Show paper profit and loss.
    Pnl(report::PnlArgs),
    /// Show the paper equity curve.
    Equity(report::EquityArgs),
    /// Show paper trading statistics.
    Stats(report::WindowArgs),
    /// Compare paper runs.
    Compare(report::CompareArgs),
    /// Export paper trading data.
    Export(report::ExportArgs),
    /// Verify the paper ledger.
    Verify(report::WindowArgs),
    /// Manage the paper engine.
    #[command(subcommand)]
    Engine(engine::EngineCommand),
    /// Manage recorded oracle prices.
    #[command(subcommand)]
    Tape(engine::TapeCommand),
    /// Stream paper marks, fills, and gaps.
    Watch(watch::WatchArgs),
    /// Replay paper orders against recorded prices.
    Replay(replay::ReplayArgs),
    /// Show a paper run as a local HTML page.
    View(view::ViewArgs),
}

pub(crate) struct PaperCtx {
    pub paths: PaperPaths,
    pub account: String,
    pub run_id: Option<String>,
    pub settings: Settings,
}

impl PaperCtx {
    pub fn load(
        env: &Environment,
        flags: &Flags,
        requested: Option<&str>,
    ) -> Result<Self, SaiError> {
        let paths = PaperPaths::new(&env.home);
        let account = resolve(&env.home, requested)?;
        let events = read(&paths).map_err(journal_error)?;
        let run_id = fold(&events)
            .current_run(&account)
            .map(|run| run.id.clone());
        Ok(Self {
            paths,
            account,
            run_id,
            settings: crate::load_settings(flags, env)?,
        })
    }

    pub fn output(&self, mut value: Value) -> Value {
        if !value.is_object() {
            value = json!({"data": value});
        }
        let fields = value.as_object_mut().expect("paper output object");
        fields.insert("mode".into(), json!("paper"));
        fields.insert("account".into(), json!(self.account));
        fields.insert("runId".into(), json!(self.run_id));
        value
    }
}

pub(crate) fn emit(
    value: Value,
    json: bool,
    render: impl FnOnce(&Value),
) -> Result<(), SaiError> {
    if json {
        crate::local::emit(&value, true)
    } else {
        render(&value);
        Ok(())
    }
}

pub(crate) fn not_built(area: &str) -> Result<Value, SaiError> {
    Err(SaiError::new(
        Code::InvalidRequest,
        format!("Paper {area} is not built yet"),
    ))
}

pub(crate) fn journal_error(error: std::io::Error) -> SaiError {
    SaiError::new(Code::InvalidRequest, format!("Paper journal: {error}"))
}

impl PaperCommand {
    pub(crate) fn run(
        self,
        ctx: &mut PaperCtx,
        json: bool,
    ) -> Result<ExitCode, SaiError> {
        let value = match self {
            Self::Init(args) => run::init(ctx, args),
            Self::Reset(args) => run::reset(ctx, args),
            Self::Fund(args) => run::fund(ctx, args),
            Self::Withdraw(args) => run::withdraw(ctx, args),
            Self::Runs => run::runs(ctx),
            Self::Journal(args) => journal::run(ctx, args),
            Self::Trade(args) => {
                return intent::emit_outcome(
                    trade::run(ctx, args)?,
                    json,
                    trade::render,
                );
            }
            Self::Intent(args) => {
                return intent::emit_outcome(
                    intent::run(ctx, args)?,
                    json,
                    intent::render,
                );
            }
            Self::Account(args) => account::run(ctx, args),
            Self::Orders(args) => orders::orders(ctx, args),
            Self::Fills(args) => orders::fills(ctx, args),
            Self::Pnl(args) => report::pnl(ctx, args),
            Self::Equity(args) => report::equity(ctx, args),
            Self::Stats(args) => report::stats(ctx, args),
            Self::Compare(args) => report::compare(ctx, args),
            Self::Export(args) => report::export(ctx, args),
            Self::Verify(args) => report::verify(ctx, args),
            Self::Engine(args) => engine::engine(ctx, args),
            Self::Tape(args) => engine::tape(ctx, args),
            Self::Watch(args) => watch::run(ctx, args),
            Self::Replay(args) => replay::run(ctx, args),
            Self::View(args) => view::run(ctx, args),
        }?;
        emit(ctx.output(value), json, |value| println!("{value:#}"))?;
        Ok(ExitCode::Ok)
    }
}
