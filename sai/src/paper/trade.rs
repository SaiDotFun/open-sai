use std::time::Duration;

use clap::{Args, Subcommand, ValueEnum};
use sai_core::{
    errors::{Code, SaiError},
    keeper::{self, Keeper, MarketSymbol},
    log::EventContext,
    paper::{
        engine,
        events::{self, Event, EventKind, MutationIntent, Order, TakeProfitUpdate},
        journal::update,
        rules::{self, RuleParams},
        state::{PaperBook, Position, Run, fold},
    },
    storage::Storage,
    trade::{self, OpenTrade, Trading},
    wait,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{PaperCtx, intent, journal_error};

#[derive(Subcommand)]
pub(crate) enum TradeCommand {
    /// Open a market, limit, or stop order.
    Open(OpenArgs),
    /// Close an open position or cancel a resting order.
    Close(CloseArgs),
    /// Cancel a resting order.
    Cancel(TradeArgs),
    /// Reduce an open position by a whole percentage.
    PartialClose(PartialCloseArgs),
    /// Set or clear take-profit and stop-loss prices.
    Tpsl(TpslArgs),
    /// Set target leverage.
    Leverage(LeverageArgs),
    /// Add or remove margin.
    Margin(MarginArgs),
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Side {
    Long,
    Short,
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum OrderType {
    Market,
    Limit,
    Stop,
}

#[derive(Args)]
pub(crate) struct OpenArgs {
    #[arg(long, allow_negative_numbers = true)]
    pub market: String,
    #[arg(long)]
    pub side: Side,
    #[arg(long = "type")]
    pub order_type: OrderType,
    #[arg(long, allow_negative_numbers = true)]
    pub amount: String,
    #[arg(long, allow_negative_numbers = true)]
    pub leverage: String,
    #[arg(long, allow_negative_numbers = true)]
    pub price: Option<String>,
    #[arg(long, allow_negative_numbers = true)]
    pub slippage: String,
    #[arg(long, allow_negative_numbers = true)]
    pub take_profit: Option<String>,
    #[arg(long, allow_negative_numbers = true)]
    pub stop_loss: Option<String>,
    #[command(flatten)]
    pub options: SubmitArgs,
}

#[derive(Args)]
pub(crate) struct SubmitArgs {
    /// Record why you placed the paper trade.
    #[arg(long, value_name = "TEXT")]
    pub reason: Option<String>,
    /// Wait up to 60 seconds for the paper intent outcome.
    #[arg(long)]
    pub wait: bool,
}

#[derive(Args)]
pub(crate) struct TradeArgs {
    #[arg(allow_negative_numbers = true)]
    pub trade_id: String,
    #[command(flatten)]
    pub options: SubmitArgs,
}

#[derive(Args)]
pub(crate) struct CloseArgs {
    #[command(flatten)]
    pub trade: TradeArgs,
    #[arg(long)]
    pub cancel_order: bool,
}

#[derive(Args)]
pub(crate) struct PartialCloseArgs {
    #[command(flatten)]
    pub trade: TradeArgs,
    #[arg(long)]
    pub lcd_endpoint: Option<String>,
    #[arg(long, allow_negative_numbers = true)]
    pub percent: String,
}

#[derive(Args)]
pub(crate) struct TpslArgs {
    #[command(flatten)]
    pub trade: TradeArgs,
    #[arg(long, allow_negative_numbers = true)]
    pub take_profit: Option<String>,
    #[arg(long, allow_negative_numbers = true)]
    pub stop_loss: Option<String>,
    #[arg(long)]
    pub clear_take_profit: bool,
    #[arg(long)]
    pub clear_stop_loss: bool,
}

#[derive(Args)]
pub(crate) struct LeverageArgs {
    #[command(flatten)]
    pub trade: TradeArgs,
    #[arg(long, allow_negative_numbers = true)]
    pub leverage: String,
}

#[derive(Args)]
pub(crate) struct MarginArgs {
    #[command(flatten)]
    pub trade: TradeArgs,
    #[arg(long)]
    pub lcd_endpoint: Option<String>,
    #[arg(long)]
    pub direction: String,
    #[arg(long, allow_negative_numbers = true)]
    pub amount: String,
    #[arg(long, allow_negative_numbers = true)]
    pub max_collateral_usd: Option<String>,
}

pub(crate) fn run(ctx: &PaperCtx, args: TradeCommand) -> Result<Value, SaiError> {
    let run_id = ctx.run_id.as_deref().ok_or_else(no_run)?;
    let lcd_endpoint = match &args {
        TradeCommand::Margin(args) => args.lcd_endpoint.clone(),
        TradeCommand::PartialClose(args) => args.lcd_endpoint.clone(),
        _ => None,
    };
    let (action, market, options) = prepare(ctx, args)?;
    let needs_params = !matches!(
        action,
        Action::Change {
            change: Change::Cancel | Change::Close(_) | Change::Tpsl { .. },
            ..
        }
    );
    let needs_height = matches!(
        action,
        Action::Open(_)
            | Action::Change {
                change: Change::Close(_),
                ..
            }
    );
    let lcd_endpoint = lcd_endpoint
        .as_deref()
        .unwrap_or_else(|| ctx.settings.lcd_endpoint());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| SaiError::internal())?;
    let (mut snapshot, params, chain) = runtime.block_on(crate::repl::interruptible(snapshot(
        ctx,
        &market,
        needs_params,
        needs_height,
        lcd_endpoint,
    )))?;
    let chain_height = || {
        runtime.block_on(crate::repl::interruptible(engine::admission_height(
            lcd_endpoint,
            chain.as_deref().expect("queued trades load Keeper's chain"),
        )))
    };
    let intent_key = Uuid::new_v4().simple().to_string();
    let wait = options.wait;
    update(&ctx.paths, |events| {
        let pending = (|| -> Result<Vec<Event>, SaiError> {
            let book = fold(events);
            let run = current_run(&book, ctx)?;
            let latest_mark = match &action {
                Action::Open(_) => engine::latest_price_on_day(
                    &ctx.paths,
                    chrono::Utc::now().date_naive(),
                    snapshot.token_id,
                )
                .map_err(engine::engine_error)?
                .map(|write| (write.price, write.block)),
                Action::Change { .. } => {
                    super::run::latest_market_mark(ctx, snapshot.market_id, snapshot.token_id)?
                }
            };
            if let Some((price, block)) = latest_mark
                && block > snapshot.block
            {
                snapshot.price = price;
                snapshot.block = block;
            }
            let (kind, mutation) = match action {
                Action::Open(mut order) => {
                    order.order_id.clone_from(&intent_key);
                    order.market.clone_from(&snapshot.market);
                    order.market_id = Some(snapshot.market_id);
                    order.reference_price = snapshot.price;
                    order.reason = options.reason;
                    validate_open(run, &order, &snapshot, required_params(params.as_ref())?)?;
                    rules::cap_attached_take_profit(&mut order);
                    // Sample the chain after acquiring the journal lock and validating.
                    order.placed_block =
                        placement_block(&ctx.paths, snapshot.block, Some(chain_height()?))?;
                    (EventKind::OrderPlaced(order), None)
                }
                Action::Change { id, change } => {
                    snapshot.block = placement_block(&ctx.paths, snapshot.block, None)?;
                    let kind = change.apply(run, &id, &snapshot, params.as_ref())?;
                    let placed_block = if matches!(kind, EventKind::CloseRequested { .. }) {
                        snapshot.block.max(chain_height()?)
                    } else {
                        snapshot.block
                    };
                    let mutation = MutationIntent {
                        intent_key: intent_key.clone(),
                        reference_price: snapshot.price,
                        placed_block,
                        reason: options.reason,
                    };
                    (kind, Some(mutation))
                }
            };
            let mut event = Event::new(&ctx.account, run_id, ctx.origin, kind);
            event.intent = mutation;
            trade_events(run, event, snapshot.block)
        })();
        Ok(match pending {
            Ok(events) => (events, Ok(())),
            Err(error) => (Vec::new(), Err(error)),
        })
    })
    .map_err(journal_error)??;
    if let Err(mut error) = engine::ensure_running(&ctx.paths, &ctx.settings) {
        error.message = format!("Paper intent recorded. {}", error.message);
        error.intent_key = Some(intent_key);
        return Err(error);
    }

    let reference_price = json!(snapshot.price.to_string());
    if wait {
        let mut result = intent::wait_for(
            ctx,
            Some(&ctx.account),
            Some(run_id),
            &intent_key,
            Duration::from_secs_f64(wait::DEFAULT_TIMEOUT),
        )?;
        result["status"] = result["outcome"].clone();
        result["referencePrice"] = reference_price;
        return Ok(result);
    }
    Ok(ctx.output(json!({
        "addr": ctx.account, "intentKey": intent_key, "status": "accepted",
        "message": "Paper intent recorded.", "referencePrice": reference_price,
    })))
}

fn trade_events(run: &Run, event: Event, block: u64) -> Result<Vec<Event>, SaiError> {
    let (id, leverage) = match &event.kind {
        EventKind::LeverageChanged {
            position_id,
            leverage,
            ..
        }
        | EventKind::MarginChanged {
            position_id,
            leverage: Some(leverage),
            ..
        } => (position_id, *leverage),
        _ => return Ok(vec![event]),
    };
    let position = position(run, id)?;
    let side = position.order.side;
    let entry = position.entry_price;
    rules::validate_tpsl(side, entry, position.order.tp, position.order.sl)?;
    let Some(stop) = position.order.sl else {
        return Ok(vec![event]);
    };
    const MAX_STOP_LOSS_MULTIPLE: f64 = 0.9;
    let loss_distance = entry * MAX_STOP_LOSS_MULTIPLE / leverage;
    let exceeds_loss_limit = match side {
        events::Side::Long => stop < entry - loss_distance,
        events::Side::Short => stop > entry + loss_distance,
    };
    if !exceeds_loss_limit {
        return Ok(vec![event]);
    }

    let armed_block = block.max(position.opened_block).max(position.armed_block);
    let stop_clear = Event {
        kind: EventKind::TpslChanged {
            position_id: id.clone(),
            tp: position.order.tp,
            sl: None,
            armed_block,
            tp_armed_block: None,
            sl_armed_block: Some(armed_block),
        },
        intent: None,
        ..event.clone()
    };
    // Include the stop clear in the position projected through the resize receipt.
    Ok(vec![stop_clear, event])
}

pub(super) fn render(value: &Value) {
    if let (Some(key), Some(status)) = (value["intentKey"].as_str(), value["status"].as_str()) {
        println!("Paper intent {key}: {status}");
    }
    if !value["receipt"].is_null() {
        println!("{:#}", value["receipt"]);
    }
    if let Some(message) = value.get("code").and_then(|_| value["message"].as_str()) {
        eprintln!("{message}");
    }
}

enum Action {
    Open(Order),
    Change { id: String, change: Change },
}

enum Change {
    Cancel,
    Close(u8),
    Tpsl { tp: PricePatch, sl: PricePatch },
    Leverage(f64),
    Margin { delta: f64, cap: Option<f64> },
}

enum PricePatch {
    Keep,
    Clear,
    Set(f64),
}

impl PricePatch {
    fn parse(price: Option<&str>, clear: bool) -> Result<Self, SaiError> {
        match price {
            Some(price) => Ok(Self::Set(decimal(price, "TP/SL price")?)),
            None if clear => Ok(Self::Clear),
            None => Ok(Self::Keep),
        }
    }

    fn apply(self, current: Option<f64>) -> Option<f64> {
        match self {
            Self::Keep => current,
            Self::Clear => None,
            Self::Set(price) => Some(price),
        }
    }
}

fn prepare(ctx: &PaperCtx, args: TradeCommand) -> Result<(Action, String, SubmitArgs), SaiError> {
    let (target, change) = match args {
        TradeCommand::Open(args) => {
            // Market symbols are resolved by the public snapshot. The live validator
            // needs only a syntactically valid index to check the other open flags.
            let market = if keeper::is_market_symbol(&args.market) {
                "0"
            } else {
                &args.market
            };
            let side = match args.side {
                Side::Long => (trade::Side::Long, events::Side::Long),
                Side::Short => (trade::Side::Short, events::Side::Short),
            };
            let order_type = match args.order_type {
                OrderType::Market => (trade::OrderType::Market, events::OrderType::Market),
                OrderType::Limit => (trade::OrderType::Limit, events::OrderType::Limit),
                OrderType::Stop => (trade::OrderType::Stop, events::OrderType::Stop),
            };
            OpenTrade {
                market,
                side: side.0,
                order_type: order_type.0,
                amount: &args.amount,
                leverage: &args.leverage,
                price: args.price.as_deref(),
                slippage: &args.slippage,
                take_profit: args.take_profit.as_deref(),
                stop_loss: args.stop_loss.as_deref(),
            }
            .preview()?;
            let order = Order {
                order_id: String::new(),
                market: String::new(),
                market_id: None,
                side: side.1,
                order_type: order_type.1,
                collateral_usd: decimal(&args.amount, "Amount")?,
                leverage: decimal(&args.leverage, "Leverage")?,
                trigger_price: args
                    .price
                    .as_deref()
                    .filter(|_| !matches!(args.order_type, OrderType::Market))
                    .map(|price| decimal(price, "Price"))
                    .transpose()?,
                slippage_pct: args.slippage.parse().map_err(|_| SaiError::internal())?,
                tp: args
                    .take_profit
                    .as_deref()
                    .map(|price| decimal(price, "Take-profit"))
                    .transpose()?,
                requested_tp: None,
                sl: args
                    .stop_loss
                    .as_deref()
                    .map(|price| decimal(price, "Stop-loss"))
                    .transpose()?,
                reference_price: 0.0,
                placed_block: 0,
                reason: None,
            };
            return Ok((Action::Open(order), args.market, args.options));
        }
        TradeCommand::Close(args) if args.cancel_order => (args.trade, Change::Cancel),
        TradeCommand::Close(args) => (args.trade, Change::Close(100)),
        TradeCommand::Cancel(args) => (args, Change::Cancel),
        TradeCommand::PartialClose(args) => {
            let percent = trade::parse_partial_close_percent(&args.percent)?;
            (args.trade, Change::Close(percent))
        }
        TradeCommand::Tpsl(args) => {
            let tp = args.take_profit.as_deref();
            let sl = args.stop_loss.as_deref();
            // The live validator takes a numeric on-chain position ID.
            trade::tpsl_preview("0", tp, sl, args.clear_take_profit, args.clear_stop_loss)?;
            (
                args.trade,
                Change::Tpsl {
                    tp: PricePatch::parse(tp, args.clear_take_profit)?,
                    sl: PricePatch::parse(sl, args.clear_stop_loss)?,
                },
            )
        }
        TradeCommand::Leverage(args) => (
            args.trade,
            Change::Leverage(decimal(&args.leverage, "Leverage")?),
        ),
        TradeCommand::Margin(args) => {
            if args.direction == "remove" && args.max_collateral_usd.is_some() {
                return Err(invalid("--max-collateral-usd requires --direction add"));
            }
            let units = trade::positive_decimal(&args.amount, "Margin amount")?;
            if !units.is_multiple_of(10u128.pow(12)) {
                return Err(invalid(
                    "Margin amount must have at most six decimal places",
                ));
            }
            let amount = units as f64 / 1e18;
            let delta = match args.direction.as_str() {
                "add" => amount,
                "remove" => -amount,
                _ => {
                    return Err(SaiError::usage(
                        "Invalid value for '--direction': expected add or remove.",
                    ));
                }
            };
            let cap = args
                .max_collateral_usd
                .as_deref()
                .map(|cap| trade::positive_decimal(cap, "Maximum collateral in USD"))
                .transpose()?
                .map(|units| (units / 10u128.pow(12)) as f64 / 1e6);
            (args.trade, Change::Margin { delta, cap })
        }
    };
    let book = fold(&ctx.read_events()?);
    let run = current_run(&book, ctx)?;
    let id = target.trade_id;
    let order = change.order(run, &id)?;
    let market = order
        .market_id
        .map_or_else(|| order.market.clone(), |id| id.to_string());
    Ok((Action::Change { id, change }, market, target.options))
}

impl Change {
    fn order<'a>(&self, run: &'a Run, id: &str) -> Result<&'a Order, SaiError> {
        match self {
            Self::Cancel => {
                let order = run
                    .orders
                    .get(id)
                    .ok_or_else(|| invalid("No resting paper order with that ID"))?;
                if order.order_type == events::OrderType::Market {
                    return Err(invalid(
                        "Only resting paper limit and stop orders can be cancelled",
                    ));
                }
                Ok(order)
            }
            _ => Ok(&position(run, id)?.order),
        }
    }

    fn apply(
        self,
        run: &Run,
        id: &str,
        snapshot: &Snapshot,
        params: Option<&RuleParams>,
    ) -> Result<EventKind, SaiError> {
        let order = self.order(run, id)?;
        let position_id = id.to_owned();
        let event = match self {
            Self::Cancel => EventKind::OrderCancelled {
                order_id: position_id,
            },
            Self::Close(percent) => {
                if percent < 100 && !snapshot.is_open {
                    return Err(invalid("Paper market is closed"));
                }
                if run.pending_closes.contains_key(id) {
                    return Err(invalid(
                        "A paper close is already pending for that position",
                    ));
                }
                EventKind::CloseRequested {
                    position_id,
                    percent,
                }
            }
            Self::Tpsl { mut tp, sl } => {
                let position = position(run, id)?;
                if let PricePatch::Set(price) = &mut tp {
                    *price = capped_take_profit(position, *price);
                }
                let changed_price = |patch: &PricePatch| match patch {
                    PricePatch::Set(price) => Some(*price),
                    _ => None,
                };
                rules::validate_tpsl(
                    order.side,
                    snapshot.price,
                    changed_price(&tp),
                    changed_price(&sl),
                )?;
                let armed_block = snapshot
                    .block
                    .max(position.armed_block)
                    .max(position.opened_block);
                let tp_armed_block = (!matches!(tp, PricePatch::Keep)).then_some(armed_block);
                let sl_armed_block = (!matches!(sl, PricePatch::Keep)).then_some(armed_block);
                EventKind::TpslChanged {
                    position_id,
                    tp: tp.apply(order.tp),
                    sl: sl.apply(order.sl),
                    armed_block,
                    tp_armed_block,
                    sl_armed_block,
                }
            }
            Self::Leverage(leverage) => {
                let mut projected = position(run, id)?.clone();
                let collateral_usd = projected.collateral_at_leverage(leverage);
                if collateral_usd - order.collateral_usd > run.available_usd() {
                    return Err(invalid("Insufficient available paper balance"));
                }
                projected.order.leverage = leverage;
                projected.order.collateral_usd = collateral_usd;
                rules::validate_position_change(
                    &projected,
                    snapshot.price,
                    required_params(params)?,
                )?;
                EventKind::LeverageChanged {
                    position_id,
                    leverage,
                    tp_update: recapped_take_profit(&projected, snapshot.block),
                }
            }
            Self::Margin { mut delta, cap } => {
                if let Some(cap) = cap {
                    let room = cap - order.collateral_usd;
                    if room <= 0.0 {
                        return Err(invalid(
                            "The USD collateral cap leaves no room to change margin",
                        ));
                    }
                    delta = delta.signum() * delta.abs().min(room);
                }
                let mut projected = position(run, id)?.clone();
                let collateral_usd = order.collateral_usd + delta;
                if collateral_usd <= projected.open_fee_usd {
                    return Err(invalid(
                        "Keep some margin in the position; close the position to exit",
                    ));
                }
                if delta > run.available_usd() {
                    return Err(invalid("Insufficient available paper balance"));
                }
                let leverage = projected.leverage_at_collateral(collateral_usd);
                projected.order.leverage = leverage;
                projected.order.collateral_usd = collateral_usd;
                rules::validate_position_change(
                    &projected,
                    snapshot.price,
                    required_params(params)?,
                )?;
                EventKind::MarginChanged {
                    position_id,
                    collateral_usd,
                    leverage: Some(leverage),
                    tp_update: recapped_take_profit(&projected, snapshot.block),
                }
            }
        };
        Ok(event)
    }
}

fn position<'a>(run: &'a Run, id: &str) -> Result<&'a Position, SaiError> {
    run.positions
        .get(id)
        .ok_or_else(|| invalid("No open paper position with that ID"))
}

fn current_run<'a>(book: &'a PaperBook, ctx: &PaperCtx) -> Result<&'a Run, SaiError> {
    book.current_run(&ctx.account)
        .filter(|run| Some(run.id.as_str()) == ctx.run_id.as_deref())
        .ok_or_else(no_run)
}

fn no_run() -> SaiError {
    invalid("No active paper run. Run sai paper init or check whether the run was reset.")
}

fn invalid(message: &str) -> SaiError {
    SaiError::new(Code::InvalidRequest, message)
}

fn decimal(value: &str, field: &str) -> Result<f64, SaiError> {
    Ok(trade::positive_decimal(value, field)? as f64 / 1e18)
}

fn required_params(params: Option<&RuleParams>) -> Result<&RuleParams, SaiError> {
    params.ok_or_else(SaiError::internal)
}

fn placement_block(
    paths: &sai_core::paper::journal::PaperPaths,
    quote_block: u64,
    chain_height: Option<u64>,
) -> Result<u64, SaiError> {
    let seen = engine::read_status(paths)
        .map_err(engine::engine_error)?
        .and_then(|status| status.last_write_block);
    Ok(quote_block
        .max(seen.unwrap_or_default())
        .max(chain_height.unwrap_or_default()))
}

fn validate_open(
    run: &Run,
    order: &Order,
    snapshot: &Snapshot,
    params: &RuleParams,
) -> Result<(), SaiError> {
    if !snapshot.is_open {
        return Err(invalid("Paper market is closed"));
    }
    let size = order.collateral_usd * order.leverage;
    if size < snapshot.min_size {
        return Err(invalid("Position size is below the market minimum"));
    }
    rules::validate_order(run, order, params)
}

struct Snapshot {
    market_id: u64,
    token_id: u64,
    market: String,
    price: f64,
    block: u64,
    is_open: bool,
    min_size: f64,
}

fn capped_take_profit(position: &Position, price: f64) -> f64 {
    rules::capped_take_profit(
        position.order.side,
        position.entry_price,
        position.order.leverage,
        price,
    )
}

fn recapped_take_profit(position: &Position, block: u64) -> Option<TakeProfitUpdate> {
    let previous = position.order.tp?;
    let capped = capped_take_profit(position, previous);
    (capped != previous).then_some(TakeProfitUpdate {
        price: capped,
        armed_block: block.max(position.opened_block).max(position.armed_block),
    })
}

async fn snapshot(
    ctx: &PaperCtx,
    market: &str,
    needs_params: bool,
    needs_height: bool,
    lcd_endpoint: &str,
) -> Result<(Snapshot, Option<RuleParams>, Option<String>), SaiError> {
    let keeper = Keeper::new(ctx.settings.endpoint(), EventContext::quiet());
    let (markets, prices) = tokio::try_join!(
        keeper.request(keeper::MARKETS, Map::new(), None, keeper::TIMEOUT),
        keeper.request(keeper::PRICES, Map::new(), None, keeper::TIMEOUT),
    )?;
    let snapshot = parse_snapshot(&markets, &prices, market)?;
    let (params, chain) = if needs_params || needs_height {
        let home = ctx.paths.root.parent().ok_or_else(SaiError::internal)?;
        let storage = Storage::new(home);
        let trading = Trading::new(ctx.settings.endpoint(), &storage, EventContext::quiet())
            .with_lcd_endpoint(lcd_endpoint);
        if needs_params {
            let (params, chain) = trading.load_paper_market_params(snapshot.market_id).await?;
            (Some(params), Some(chain))
        } else {
            (None, Some(trading.paper_keeper_chain().await?))
        }
    } else {
        (None, None)
    };
    Ok((snapshot, params, chain))
}

fn parse_snapshot(
    markets: &Map<String, Value>,
    prices: &Map<String, Value>,
    market: &str,
) -> Result<Snapshot, SaiError> {
    let incomplete = || {
        SaiError::new(
            Code::IncompleteData,
            "Keeper returned an incomplete paper market snapshot",
        )
    };
    let number = |value: &Value| {
        value
            .as_f64()
            .or_else(|| value.as_str()?.parse().ok())
            .filter(|number| number.is_finite() && *number >= 0.0)
            .ok_or_else(incomplete)
    };
    let id = if keeper::is_market_symbol(market) {
        MarketSymbol::find(markets, market)?
            .id(market, "Unknown market symbol. Run sai market list.")?
    } else {
        market
            .parse::<u64>()
            .map_err(|_| invalid("Invalid paper market ID"))?
    };
    let market = keeper::usdc_markets(markets)?
        .find(|row| row["marketId"].as_u64() == Some(id))
        .ok_or_else(|| invalid("Unknown USDC market. Run sai market list."))?;
    let token = market["baseToken"]["id"].as_u64().ok_or_else(incomplete)?;
    let row = prices
        .get("oracle")
        .and_then(|oracle| oracle["tokenPricesUsd"].as_array())
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["token"]["id"].as_u64() == Some(token))
        })
        .ok_or_else(incomplete)?;
    let price = number(&row["priceUsd"])?;
    let block = row["lastUpdatedBlock"]["block"]
        .as_u64()
        .filter(|block| *block > 0)
        .ok_or_else(incomplete)?;
    if price == 0.0 {
        return Err(incomplete());
    }
    Ok(Snapshot {
        market_id: id,
        token_id: token,
        market: market["baseToken"]["symbol"]
            .as_str()
            .ok_or_else(incomplete)?
            .to_owned(),
        price,
        block,
        is_open: market["isOpen"].as_bool().ok_or_else(incomplete)?,
        min_size: number(&market["minPositionSizeUSD"])?,
    })
}

#[cfg(test)]
mod flag_tests;

#[cfg(test)]
mod snapshot_tests;
