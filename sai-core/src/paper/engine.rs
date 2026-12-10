mod prices;
mod process;

use std::{
    collections::BTreeMap,
    fs::{self, File},
    future::{Future, pending},
    io,
    time::Duration,
};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::{
    sync::mpsc,
    time::{self, Instant, MissedTickBehavior},
};

use crate::{
    errors::{Code, SaiError},
    keeper::{
        Keeper, MARKETS, TIMEOUT,
        stream::{self, Connection, Failure, Subscription},
        usdc_markets,
    },
    lcd,
    log::EventContext,
    settings::Settings,
    storage::Storage,
    trade::Trading,
};

use super::{
    events::{Event, EventKind, Order, Origin},
    journal::{self, PaperPaths},
    rules::{self, RuleParams, TriggerState},
    state::{PaperBook, fold},
};
use prices::PriceStore;
use process::try_lock;

pub use prices::{TapeDay, TapeWrite, list_prices, read_prices, scan as scan_tape};
pub use process::{EngineStatus, ensure_running, is_running, read_status, stop};

const TICK: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct PriceWrite {
    pub market: String,
    pub price: f64,
    pub block: u64,
    pub ts: String,
    #[serde(default)]
    pub oracle_time_unknown: bool,
}

/// Fetch the newest committed chain height for a queued market action.
pub async fn admission_height(endpoint: &str) -> Result<u64, SaiError> {
    let unavailable = || {
        SaiError::new(
            Code::IncompleteData,
            "Could not read the latest chain height for paper placement",
        )
    };
    let header = lcd::block(endpoint, "latest", Instant::now() + TIMEOUT)
        .await
        .map_err(|_| unavailable())?;
    header["height"]
        .as_u64()
        .or_else(|| header["height"].as_str()?.parse().ok())
        .filter(|height| *height > 0)
        .ok_or_else(unavailable)
}

pub fn engine_error(error: io::Error) -> SaiError {
    SaiError::new(Code::InvalidRequest, format!("Paper engine: {error}"))
}

fn timestamp(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Run the engine until asked to stop or until it has been idle past its timeout.
/// A recording watches the selected markets plus any with orders or positions.
pub async fn run(
    paths: &PaperPaths,
    settings: &Settings,
    recording: Option<&[String]>,
    interrupt: impl Future<Output = ()>,
) -> Result<bool, SaiError> {
    stream::check_endpoint(settings.ws_endpoint())?;
    let Some(lock) = try_lock(paths).map_err(engine_error)? else {
        return Ok(false);
    };
    lock.set_len(0).map_err(engine_error)?;

    let now = Utc::now();
    let previous = read_status(paths).map_err(engine_error)?;
    let paper = settings.paper();
    let mut engine = Engine {
        paths,
        lock: Some(lock),
        status: EngineStatus::new(now, previous.as_ref()),
        gap: previous.map(|status| Gap {
            block: status.last_write_block.unwrap_or_default(),
            at: status.heartbeat_at,
        }),
        book: PaperBook::default(),
        journal_len: None,
        prices: PriceStore::default(),
        params: BTreeMap::new(),
        triggers: TriggerState::default(),
        idle_since: Instant::now(),
        idle_timeout: Duration::from_secs(paper.engine_idle_minutes.saturating_mul(60)),
        recording,
        markets: BTreeMap::new(),
    };
    engine.refresh().map_err(engine_error)?;
    journal::append(paths, &[engine_event(EventKind::EngineStarted)]).map_err(engine_error)?;
    engine.status.save(paths).map_err(engine_error)?;
    eprintln!("Paper engine started (PID {})", engine.status.pid);

    let result = engine.watch(settings, interrupt).await;
    let stopped = if engine.lock.is_some() {
        journal::append(paths, &engine.stopped_events()).and_then(|()| engine.heartbeat())
    } else {
        Ok(())
    };
    eprintln!("Paper engine stopped");
    result?;
    stopped.map_err(engine_error)?;
    Ok(true)
}

struct Engine<'a> {
    paths: &'a PaperPaths,
    lock: Option<File>,
    status: EngineStatus,
    gap: Option<Gap>,
    book: PaperBook,
    journal_len: Option<u64>,
    prices: PriceStore,
    params: BTreeMap<u64, RuleParams>,
    triggers: TriggerState,
    idle_since: Instant,
    idle_timeout: Duration,
    recording: Option<&'a [String]>,
    markets: BTreeMap<u64, Market>,
}

struct Gap {
    block: u64,
    at: String,
}

struct Market {
    id: u64,
    token: u64,
    symbol: String,
}

impl Market {
    fn matches(&self, name: &str) -> bool {
        self.symbol.eq_ignore_ascii_case(name) || name.parse() == Ok(self.id)
    }
}

enum Update {
    Markets(BTreeMap<u64, Market>),
    Prices(Value),
    Disconnected,
}

impl Engine<'_> {
    async fn watch(
        &mut self,
        settings: &Settings,
        interrupt: impl Future<Output = ()>,
    ) -> Result<(), SaiError> {
        let (send, mut updates) = mpsc::channel(1);
        let home = self.paths.root.parent().ok_or_else(SaiError::internal)?;
        let storage = Storage::new(home);
        let trading = Trading::new(settings.endpoint(), &storage, EventContext::quiet())
            .with_lcd_endpoint(settings.lcd_endpoint());
        let stream = oracle_stream(settings.endpoint(), settings.ws_endpoint(), send);
        tokio::pin!(stream, interrupt);
        let mut tick = time::interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                () = &mut interrupt => return Ok(()),
                _ = tick.tick() => {
                    self.refresh().map_err(engine_error)?;
                    let lock = self.lock.as_ref().expect("engine lock");
                    if lock.metadata().map_err(engine_error)?.len() > 0
                        || self.stop_if_idle().map_err(engine_error)? {
                        return Ok(());
                    }
                    self.heartbeat().map_err(engine_error)?;
                }
                Some(update) = updates.recv() => match update {
                    Update::Markets(markets) => {
                        self.markets = markets;
                        if let Some(names) = self.recording {
                            for name in names {
                                if !self.markets.values().any(|market| market.matches(name)) {
                                    return Err(SaiError::usage(format!("Unknown paper market {name:?}")));
                                }
                            }
                        }
                        self.update_markets();
                        self.heartbeat().map_err(engine_error)?;
                    }
                    Update::Prices(payload) => {
                        loop {
                            let missing = self.record(&payload, true).map_err(engine_error)?;
                            if missing.is_empty() {
                                break;
                            }
                            if !self.load_params(&trading, missing).await {
                                self.note_gap();
                                self.record(&payload, false).map_err(engine_error)?;
                                break;
                            }
                        }
                    }
                    Update::Disconnected => {
                        self.note_gap();
                    }
                },
                () = &mut stream => return Err(SaiError::internal()),
            }
        }
    }

    fn heartbeat(&mut self) -> io::Result<()> {
        self.status.heartbeat_at = timestamp(Utc::now());
        self.status.save(self.paths)
    }

    fn refresh(&mut self) -> io::Result<()> {
        let len = match fs::metadata(&self.paths.journal) {
            Ok(metadata) => metadata.len(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
            Err(error) => return Err(error),
        };
        if self.journal_len != Some(len) {
            self.project(&journal::read(self.paths)?);
            self.journal_len = Some(len);
        }
        if self.active() {
            self.idle_since = Instant::now();
        }
        Ok(())
    }

    fn project(&mut self, events: &[Event]) {
        self.book = fold(events);
        self.status.open_orders = 0;
        self.status.open_positions = 0;
        for run in self
            .book
            .accounts
            .keys()
            .filter_map(|account| self.book.current_run(account))
        {
            self.status.open_orders += run.orders.len();
            self.status.open_positions += run.positions.len();
        }
        if self.active() {
            self.idle_since = Instant::now();
        }
        self.update_markets();
    }

    fn active(&self) -> bool {
        self.status.open_orders > 0 || self.status.open_positions > 0
    }

    fn stop_if_idle(&mut self) -> io::Result<bool> {
        if self.recording.is_some() || self.idle_since.elapsed() < self.idle_timeout {
            return Ok(false);
        }
        journal::update(self.paths, |existing| {
            self.project(existing);
            if self.active() {
                return Ok((Vec::new(), false));
            }
            let events = self.stopped_events();
            self.heartbeat()?;
            // A trade appends before it checks for the engine lock.
            self.lock.take();
            Ok((events, true))
        })
    }

    fn stopped_events(&mut self) -> Vec<Event> {
        self.take_gap(&timestamp(Utc::now()))
            .into_iter()
            .chain([engine_event(EventKind::EngineStopped)])
            .collect()
    }

    fn watches(&self, market: &Market) -> bool {
        self.recording.is_none_or(|names| {
            names.is_empty()
                || names.iter().any(|name| market.matches(name))
                || self.has_exposure(market)
        })
    }

    fn has_exposure(&self, market: &Market) -> bool {
        let matches = |order: &Order| match order.market_id {
            Some(id) => id == market.id,
            None => {
                order.market.parse::<u64>() == Ok(market.id)
                    || (self.is_legacy_market(market)
                        && market.symbol.eq_ignore_ascii_case(&order.market))
            }
        };
        self.book.accounts.keys().any(|account| {
            self.book.current_run(account).is_some_and(|run| {
                run.orders.values().any(matches)
                    || run
                        .positions
                        .values()
                        .any(|position| matches(&position.order))
            })
        })
    }

    fn is_legacy_market(&self, market: &Market) -> bool {
        self.markets
            .values()
            .find(|candidate| candidate.token == market.token)
            .is_some_and(|candidate| candidate.id == market.id)
    }

    async fn load_params(&mut self, trading: &Trading<'_>, missing: Vec<u64>) -> bool {
        let mut loaded = true;
        for id in missing {
            match trading.load_paper_market_params(id).await {
                Ok(params) => {
                    self.params.insert(id, params);
                }
                Err(error) => {
                    loaded = false;
                    eprintln!("Paper engine could not load fee rules for market {id}: {error}");
                }
            }
        }
        loaded
    }

    fn update_markets(&mut self) {
        self.status.markets_watched = self
            .markets
            .values()
            .filter(|market| self.watches(market))
            .map(|market| market.symbol.clone())
            .collect();
        self.status.markets_watched.sort();
        self.status.markets_watched.dedup();
    }

    fn record(&mut self, payload: &Value, require_params: bool) -> io::Result<Vec<u64>> {
        let now = Utc::now();
        journal::update(self.paths, |existing| {
            self.project(existing);
            let writes = self.snapshot_writes(payload, now);
            if let Some(block) = writes.iter().map(|write| write.block).max()
                && self.status.last_write_block.is_none_or(|seen| block > seen)
            {
                self.status.last_write_block = Some(block);
                self.status.last_write_at = Some(timestamp(now));
                // Placement reads this block under the same journal lock, even
                // while fee rules for this snapshot are still loading.
                self.status.save(self.paths)?;
            }
            let missing: Vec<_> = writes
                .iter()
                .filter(|write| self.prices.is_new(write))
                .flat_map(|write| {
                    self.markets
                        .values()
                        .filter(|market| market.token == write.token)
                })
                .filter(|market| self.has_exposure(market) && !self.params.contains_key(&market.id))
                .map(|market| market.id)
                .collect();
            // Load fee rules outside the journal lock, then retry this same snapshot.
            if require_params && !missing.is_empty() {
                return Ok((Vec::new(), missing));
            }
            let writes = self.prices.record(self.paths, now.date_naive(), writes)?;
            let mut events: Vec<_> = self.take_gap(&timestamp(now)).into_iter().collect();
            let mut projected = Vec::new();
            for write in writes {
                let market_ids: Vec<_> = self
                    .markets
                    .values()
                    .filter(|market| market.token == write.token)
                    .map(|market| market.id)
                    .collect();
                let write = PriceWrite::from(write);
                for id in market_ids {
                    let Some(params) = self.params.get(&id) else {
                        continue;
                    };
                    let include_legacy = self.is_legacy_market(&self.markets[&id]);
                    let settled = rules::on_market_price(
                        &self.book,
                        &write,
                        params,
                        &mut self.triggers,
                        Some(id),
                        include_legacy,
                    );
                    if !settled.is_empty() {
                        if projected.is_empty() {
                            projected.extend_from_slice(existing);
                        }
                        projected.extend_from_slice(&settled);
                        events.extend(settled);
                        self.project(&projected);
                    }
                }
            }
            Ok((events, Vec::new()))
        })
    }

    fn note_gap(&mut self) {
        self.gap.get_or_insert_with(|| Gap {
            block: self.status.last_write_block.unwrap_or_default(),
            at: timestamp(Utc::now()),
        });
    }

    fn snapshot_writes(&self, payload: &Value, now: DateTime<Utc>) -> Vec<TapeWrite> {
        let seen_at = now.fixed_offset();
        payload["data"]["tokenPricesUsd"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| {
                let token = row["token"]["id"].as_u64()?;
                let market = self
                    .markets
                    .values()
                    .find(|market| market.token == token && self.watches(market))?;
                let price = row["priceUsd"]
                    .as_f64()
                    .or_else(|| row["priceUsd"].as_str()?.parse().ok())?;
                let block = row["lastUpdatedBlock"]["block"].as_u64()?;
                if !price.is_finite() || price <= 0.0 || block == 0 {
                    return None;
                }
                Some(TapeWrite {
                    token,
                    symbol: market.symbol.clone(),
                    price,
                    block,
                    block_ts: row["lastUpdatedBlock"]["block_ts"]
                        .as_str()
                        .and_then(|value| DateTime::parse_from_rfc3339(value).ok()),
                    seen_at,
                })
            })
            .collect()
    }

    fn take_gap(&mut self, to_ts: &str) -> Option<Event> {
        self.gap.take().map(|gap| {
            engine_event(EventKind::Gap {
                from_block: gap.block,
                to_block: self.status.last_write_block.unwrap_or(gap.block),
                from_ts: gap.at,
                to_ts: to_ts.into(),
            })
        })
    }
}

impl From<TapeWrite> for PriceWrite {
    fn from(write: TapeWrite) -> Self {
        let oracle_time = write.block_ts.filter(|time| time.timestamp() > 0);
        Self {
            market: write.symbol,
            price: write.price,
            block: write.block,
            ts: oracle_time
                .unwrap_or(write.seen_at)
                .to_rfc3339_opts(SecondsFormat::AutoSi, true),
            oracle_time_unknown: oracle_time.is_none(),
        }
    }
}

fn engine_event(kind: EventKind) -> Event {
    Event::new("local", "engine", Origin::Engine, kind)
}

async fn oracle_stream(http: &str, ws: &str, send: mpsc::Sender<Update>) {
    let keeper = Keeper::new(http, EventContext::quiet());
    let mut backoff = Duration::from_secs(1);
    loop {
        match keeper
            .read_until(MARKETS, Map::new(), TIMEOUT, pending())
            .await
            .and_then(parse_markets)
        {
            Ok(markets) => {
                if send.send(Update::Markets(markets)).await.is_err() {
                    return;
                }
                break;
            }
            Err(_) => eprintln!(
                "Paper engine could not load Keeper markets. Retrying in {}s",
                backoff.as_secs()
            ),
        }
        time::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
    backoff = Duration::from_secs(1);
    let mut interrupt = std::pin::pin!(pending());
    loop {
        let failure = match Connection::open(ws, &Subscription::Prices, interrupt.as_mut()).await {
            Ok(mut connection) => loop {
                match connection.next(None).await {
                    Ok(payload) => {
                        backoff = Duration::from_secs(1);
                        if send.send(Update::Prices(payload)).await.is_err() {
                            return;
                        }
                    }
                    Err(failure) => break failure,
                }
            },
            Err(failure) => failure,
        };
        let reason = match failure {
            Failure::Disconnected(reason) => reason,
            Failure::Protocol(_) => "Keeper rejected the price stream",
        };
        eprintln!(
            "Paper engine stream disconnected ({reason}). Retrying in {}s",
            backoff.as_secs()
        );
        if send.send(Update::Disconnected).await.is_err() {
            return;
        }
        time::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

fn parse_markets(data: Map<String, Value>) -> Result<BTreeMap<u64, Market>, SaiError> {
    let markets = usdc_markets(&data)?
        .map(|row| {
            let id = row["marketId"].as_u64().ok_or_else(SaiError::internal)?;
            let token = row["baseToken"]["id"]
                .as_u64()
                .ok_or_else(SaiError::internal)?;
            let symbol = row["baseToken"]["symbol"]
                .as_str()
                .ok_or_else(SaiError::internal)?;
            Ok((
                id,
                Market {
                    id,
                    token,
                    symbol: symbol.into(),
                },
            ))
        })
        .collect::<Result<BTreeMap<_, _>, SaiError>>()?;
    if markets.is_empty() {
        return Err(SaiError::new(
            Code::IncompleteData,
            "Keeper returned no paper markets",
        ));
    }
    Ok(markets)
}

#[cfg(test)]
mod tests;
