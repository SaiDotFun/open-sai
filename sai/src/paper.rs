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
        events::{Event, Origin},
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
    pub account_explicit: bool,
    pub run_id: Option<String>,
    pub settings: Settings,
    pub origin: Origin,
}

impl PaperCtx {
    pub fn load(
        env: &Environment,
        flags: &Flags,
        requested: Option<&str>,
        command: &PaperCommand,
    ) -> Result<Self, SaiError> {
        let settings = crate::load_settings(flags, env)?;
        settings.validate_paper()?;
        let paths = PaperPaths::new(&env.home);
        let account = match requested {
            Some(addr) if matches!(command, PaperCommand::Intent(_)) => {
                intent::journal_address(addr)?
            }
            _ => resolve(
                &env.home,
                requested.or(command.key_only_intent().then_some("local")),
            )?,
        };
        let events = read(&paths).map_err(journal_error)?;
        let run_id = fold(&events)
            .current_run(&account)
            .map(|run| run.id.clone());
        Ok(Self {
            paths,
            account,
            account_explicit: requested.is_some(),
            run_id,
            settings,
            origin: Origin::Cli,
        })
    }

    pub fn read_events(&self) -> Result<Vec<Event>, SaiError> {
        read(&self.paths).map_err(journal_error)
    }

    pub fn output(&self, mut value: Value) -> Value {
        if !value.is_object() {
            value = json!({"data": value});
        }
        let fields = value.as_object_mut().expect("paper output object");
        fields.insert("mode".into(), json!("paper"));
        fields.insert("account".into(), json!(self.account));
        fields.entry("runId").or_insert_with(|| json!(self.run_id));
        value
    }
}

pub(crate) fn emit(value: Value, json: bool, render: impl FnOnce(&Value)) -> Result<(), SaiError> {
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
    let message = if error.kind() == std::io::ErrorKind::InvalidInput {
        error.to_string()
    } else {
        format!("Paper journal: {error}")
    };
    SaiError::new(Code::InvalidRequest, message)
}

impl PaperCommand {
    fn key_only_intent(&self) -> bool {
        matches!(
            self,
            Self::Intent(
                intent::IntentCommand::Status {
                    addr: None,
                    key: Some(_)
                } | intent::IntentCommand::Wait {
                    addr: None,
                    key: None,
                    ..
                }
            )
        )
    }

    pub(crate) fn account_override(&self) -> Option<&str> {
        match self {
            Self::Account(command) => command.account_override(),
            Self::Intent(command) => match command {
                intent::IntentCommand::Local { addr }
                | intent::IntentCommand::Status { addr, .. } => addr.as_deref(),
                intent::IntentCommand::Wait {
                    identity,
                    key: Some(_),
                    ..
                } => Some(identity),
                intent::IntentCommand::Wait { addr, .. } => addr.as_deref(),
            },
            _ => None,
        }
    }

    pub(crate) fn run(self, ctx: &mut PaperCtx, json: bool) -> Result<ExitCode, SaiError> {
        let pretty = |value: &Value| println!("{value:#}");
        let (value, render): (_, fn(&Value)) = match self {
            Self::Init(args) => (run::init(ctx, args), run::render_start),
            Self::Reset(args) => (run::reset(ctx, args), run::render_start),
            Self::Fund(args) => (run::fund(ctx, args), run::render_cash),
            Self::Withdraw(args) => (run::withdraw(ctx, args), run::render_cash),
            Self::Runs => (run::runs(ctx), run::render_runs),
            Self::Journal(args) => (journal::run(ctx, args), journal::render),
            Self::Trade(args) => {
                return intent::emit_outcome(trade::run(ctx, args)?, json, trade::render);
            }
            Self::Intent(args) => {
                return intent::emit_outcome(intent::run(ctx, args)?, json, intent::render);
            }
            Self::Account(args) => (account::run(ctx, args), account::render),
            Self::Orders(args) => (orders::orders(ctx, args), |value| {
                orders::render_orders(&value["orders"], "Paper orders");
            }),
            Self::Fills(args) => (orders::fills(ctx, args), orders::render_fills),
            Self::Pnl(args) => (report::pnl(ctx, args), pretty),
            Self::Equity(args) => (report::equity(ctx, args), pretty),
            Self::Stats(args) => (report::stats(ctx, args), pretty),
            Self::Compare(args) => (report::compare(ctx, args), report::render_compare),
            Self::Export(args) => (report::export(ctx, args), pretty),
            Self::Verify(args) => (report::verify(ctx, args), pretty),
            Self::Engine(args) => {
                return engine::dispatch_engine(ctx, args, json).map(|()| ExitCode::Ok);
            }
            Self::Tape(args) => {
                return engine::dispatch_tape(ctx, args, json).map(|()| ExitCode::Ok);
            }
            Self::Watch(args) => (watch::run(ctx, args), pretty),
            Self::Replay(args) => (replay::run(ctx, args), pretty),
            Self::View(args) => (view::run(ctx, args), pretty),
        };
        emit(ctx.output(value?), json, render)?;
        Ok(ExitCode::Ok)
    }
}
