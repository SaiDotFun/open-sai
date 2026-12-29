//! Reporting over one account's run, using the journal and optional oracle tape.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, NaiveDate, SecondsFormat, TimeDelta, Utc};
use serde::{Serialize, Serializer};
use serde_json::{Value, json};

use super::{
    engine::PriceWrite,
    events::{Close, CloseType, Event, EventKind, Origin, Side},
    rules::{MAX_PROFIT_MULTIPLE, remaining_collateral, unrealized_pnl_usd},
    state::{PaperBook, Position, Run, fold_into, usd, usd_display},
};

type Time = DateTime<Utc>;

#[derive(Clone, Copy, Debug, Default)]
pub struct Window {
    since: Option<Time>,
    until: Option<Time>,
}

/// What is wrong with a window's bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowError {
    Since,
    Until,
    Order,
}

impl WindowError {
    /// Name the bounds as the caller wrote them: `--` for flags, or nothing.
    pub fn message(self, prefix: &str) -> String {
        let name = match self {
            Self::Since => "since",
            Self::Until => "until",
            Self::Order => return format!("{prefix}since must be at or before {prefix}until."),
        };
        format!(
            "{prefix}{name} must be an RFC 3339 timestamp or a UTC date, such as 2026-12-10T08:30:00Z or 2026-12-10."
        )
    }
}

impl Window {
    /// RFC 3339 timestamps are inclusive. Dates include the whole UTC day.
    pub fn parse(since: Option<&str>, until: Option<&str>) -> Result<Self, WindowError> {
        let bound = |value: Option<&str>, end, error| {
            value
                .map(|value| boundary(value, end).ok_or(error))
                .transpose()
        };
        let since = bound(since, false, WindowError::Since)?;
        let until = bound(until, true, WindowError::Until)?;
        if since.zip(until).is_some_and(|(since, until)| since > until) {
            return Err(WindowError::Order);
        }
        Ok(Self { since, until })
    }

    /// Whether an event's timestamp is in the window. An unreadable timestamp
    /// is only in a window without bounds.
    pub fn contains(&self, ts: &str) -> bool {
        (self.since.is_none() && self.until.is_none())
            || timestamp(ts).is_ok_and(|time| {
                self.since.is_none_or(|since| since <= time)
                    && self.until.is_none_or(|until| time <= until)
            })
    }
}

fn timestamp(value: &str) -> Result<Time, String> {
    DateTime::parse_from_rfc3339(value)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|err| format!("Invalid RFC 3339 timestamp {value:?}: {err}"))
}

fn midnight(date: NaiveDate) -> Time {
    date.and_hms_opt(0, 0, 0).expect("valid midnight").and_utc()
}

fn boundary(value: &str, end: bool) -> Option<Time> {
    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        let time = if end {
            date.and_hms_nano_opt(23, 59, 59, 999_999_999)
        } else {
            date.and_hms_opt(0, 0, 0)
        };
        return Some(time.expect("valid day boundary").and_utc());
    }
    // This also takes the looser spellings that `paper fills --since` always took.
    value.parse().ok()
}

#[derive(Clone, Copy, Debug)]
pub enum GroupBy {
    Market,
    Day,
    Position,
}

#[derive(Clone, Copy, Debug, Default)]
pub enum Interval {
    Hour,
    #[default]
    Day,
}

impl Interval {
    fn duration(self) -> Duration {
        match self {
            Self::Hour => Duration::hours(1),
            Self::Day => Duration::days(1),
        }
    }
}

/// The highest-block price observed at or before a valuation time, indexed by market.
#[derive(Default)]
pub struct PriceTape {
    markets: BTreeMap<String, Vec<(Time, u64, f64)>>,
}

impl PriceTape {
    pub fn new(writes: impl IntoIterator<Item = PriceWrite>) -> Result<Self, String> {
        let mut tape = Self::default();
        for write in writes {
            if !write.price.is_finite() || write.price <= 0.0 {
                return Err(format!(
                    "Invalid price for {} at block {}",
                    write.market, write.block
                ));
            }
            tape.markets.entry(write.market).or_default().push((
                timestamp(&write.ts)?,
                write.block,
                write.price,
            ));
        }
        for prices in tape.markets.values_mut() {
            prices.sort_by_key(|&(time, block, _)| (time, block));
            let mut highest = 0;
            // A late write from an earlier block cannot become the mark.
            prices.retain(|&(_, block, _)| {
                let eligible = block >= highest;
                highest = highest.max(block);
                eligible
            });
        }
        Ok(tape)
    }

    fn mark(&self, position: &Position, time: Time, inclusive: bool) -> Option<f64> {
        let writes = self.markets.get(&position.order.market)?;
        let index = writes.partition_point(|&(ts, _, _)| ts < time || (inclusive && ts == time));
        let &(_, block, price) = writes.get(index.checked_sub(1)?)?;
        (block >= position.opened_block).then_some(price)
    }
}

#[derive(Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Valuation {
    balance_usd: f64,
    unrealized_pnl_usd: f64,
    equity_usd: f64,
    unmarked_positions: usize,
}

fn mark_position(
    tape: &PriceTape,
    position: &Position,
    time: Time,
    inclusive: bool,
) -> Option<f64> {
    tape.mark(position, time, inclusive).map(|price| {
        unrealized_pnl_usd(position, price)
            .min(MAX_PROFIT_MULTIPLE * remaining_collateral(position))
    })
}

fn valuation(run: &Run, tape: &PriceTape, time: Time, inclusive: bool) -> Valuation {
    let mut value = Valuation {
        balance_usd: run.balance_usd,
        ..Valuation::default()
    };
    for position in run.positions.values() {
        match mark_position(tape, position, time, inclusive) {
            Some(pnl) => value.unrealized_pnl_usd += pnl,
            None => value.unmarked_positions += 1,
        }
    }
    value.equity_usd = value.balance_usd + value.unrealized_pnl_usd;
    value
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Activity {
    funded_usd: f64,
    withdrawn_usd: f64,
    realized_pnl_usd: f64,
    fees_usd: f64,
}

impl Activity {
    fn record(&mut self, event: &EventKind) {
        match event {
            EventKind::Funded { amount_usd } => self.funded_usd += amount_usd,
            EventKind::Withdrawn { amount_usd } => self.withdrawn_usd += amount_usd,
            EventKind::OrderFilled { fee_usd, .. } => self.fees_usd += fee_usd,
            EventKind::PositionClosed(close) | EventKind::PositionPartiallyClosed(close) => {
                self.realized_pnl_usd += close.pnl_usd;
                self.fees_usd += close.fee_usd;
            }
            _ => {}
        }
    }
}

/// A time window for one run. Events outside the window can still establish its opening state.
pub struct Report<'a> {
    account: &'a str,
    run: &'a Run,
    events: Vec<(Time, &'a Event)>,
    tape: &'a PriceTape,
    bounds: Option<(Time, Time)>,
    started: Time,
}

impl<'a> Report<'a> {
    pub fn new(
        account: &'a str,
        run: &'a Run,
        events: &'a [Event],
        tape: &'a PriceTape,
        window: Window,
        as_of: Time,
    ) -> Result<Self, String> {
        let started = timestamp(&run.started_at)?;
        let since = window.since.map_or(started, |time| time.max(started));
        let ended = run.ended_at.as_deref().map(timestamp).transpose()?;
        let until = window.until.unwrap_or(as_of).min(ended.unwrap_or(as_of));
        let mut run_events = Vec::new();
        for event in events {
            if let (Origin::Engine, EventKind::Gap { from_ts, to_ts, .. }) =
                (&event.origin, &event.kind)
            {
                if since <= until && timestamp(from_ts)? <= until && since <= timestamp(to_ts)? {
                    // A gap can be recorded after an overlapping run or window ended.
                    run_events.push((timestamp(&event.ts)?.clamp(since, until), event));
                }
            } else if event.account == account && event.run_id == run.id {
                run_events.push((timestamp(&event.ts)?, event));
            }
        }
        run_events.sort_by_key(|&(time, _)| time);
        Ok(Self {
            account,
            run,
            events: run_events,
            tape,
            bounds: (since <= until).then_some((since, until)),
            started,
        })
    }

    fn index(&self, time: Time, inclusive: bool) -> usize {
        self.events
            .partition_point(|&(ts, _)| ts < time || (inclusive && ts == time))
    }

    fn selected(&self) -> &[(Time, &'a Event)] {
        match self.bounds {
            Some((since, until)) => &self.events[self.index(since, false)..self.index(until, true)],
            None => &[],
        }
    }

    fn activity(&self) -> Activity {
        let mut activity = Activity::default();
        for (_, event) in self.selected() {
            activity.record(&event.kind);
        }
        activity
    }

    fn opening(&self) -> Option<Valuation> {
        let (since, _) = self.bounds?;
        if since == self.started {
            return Some(Valuation {
                balance_usd: self.run.starting_capital_usd,
                equity_usd: self.run.starting_capital_usd,
                ..Valuation::default()
            });
        }
        self.snapshot(since, false)
            .map(|run| valuation(&run, self.tape, since, false))
    }

    fn ending(&self) -> Option<(Time, Run, Valuation)> {
        let (_, until) = self.bounds?;
        let run = self.snapshot(until, true)?;
        let value = valuation(&run, self.tape, until, true);
        Some((until, run, value))
    }

    fn snapshot(&self, time: Time, inclusive: bool) -> Option<Run> {
        let mut book = PaperBook::default();
        fold_into(
            &mut book,
            self.events[..self.index(time, inclusive)]
                .iter()
                .map(|&(_, event)| event),
        );
        book.accounts
            .get_mut(self.account)?
            .runs
            .remove(&self.run.id)
    }

    fn capital_and_return(&self, activity: &Activity) -> (Option<f64>, Option<f64>) {
        let opening = self.opening().map(|value| value.equity_usd);
        let ending = self.ending().map(|(_, _, value)| value.equity_usd);
        capital_and_return(opening, ending, activity)
    }
}

fn capital_and_return(
    opening: Option<f64>,
    ending: Option<f64>,
    activity: &Activity,
) -> (Option<f64>, Option<f64>) {
    let capital = opening.map(|equity| equity + activity.funded_usd);
    let rate = capital
        .filter(|&capital| capital > 0.0)
        .and_then(|capital| Some(100.0 * (ending? + activity.withdrawn_usd - capital) / capital));
    (capital, rate)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EquityPoint {
    #[serde(serialize_with = "serialize_time")]
    ts: Time,
    #[serde(flatten)]
    value: Valuation,
}

fn serialize_time<S: Serializer>(time: &Time, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&time.to_rfc3339_opts(SecondsFormat::AutoSi, true))
}

impl Report<'_> {
    pub fn pnl(&self, by: Option<GroupBy>) -> Value {
        let activity = self.activity();
        let opening = self.opening();
        let ending = self.ending();
        let value = ending.as_ref().map(|(_, _, value)| value);
        let (capital, rate) = capital_and_return(
            opening.map(|value| value.equity_usd),
            value.map(|value| value.equity_usd),
            &activity,
        );
        let mut result = json!({
            "startingCapitalUsd": self.run.starting_capital_usd,
            "fundedUsd": activity.funded_usd,
            "withdrawnUsd": activity.withdrawn_usd,
            "realizedPnlUsd": activity.realized_pnl_usd,
            "feesUsd": activity.fees_usd,
            "balanceUsd": value.map(|value| value.balance_usd),
            "openingEquityUsd": opening.map(|value| value.equity_usd),
            "openingUnmarkedPositions": opening.map(|value| value.unmarked_positions),
            "openingUnrealizedPnlUsd": opening.map(|value| value.unrealized_pnl_usd),
            "unrealizedPnlUsd": value.map(|value| value.unrealized_pnl_usd),
            "unmarkedPositions": value.map(|value| value.unmarked_positions),
            "equityUsd": value.map(|value| value.equity_usd),
            "capitalInUsd": capital,
            "returnPct": rate,
        });
        if let Some(by) = by {
            let (name, groups) = match by {
                GroupBy::Market => ("market", self.trade_groups(by, ending.as_ref())),
                GroupBy::Position => ("position", self.trade_groups(by, ending.as_ref())),
                GroupBy::Day => ("day", self.day_groups(opening)),
            };
            result["by"] = json!(name);
            result["groups"] = json!(groups);
        }
        result
    }

    fn trade_groups(&self, by: GroupBy, ending: Option<&(Time, Run, Valuation)>) -> Vec<Value> {
        #[derive(Default, Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Group {
            realized_pnl_usd: f64,
            fees_usd: f64,
            opening_unrealized_pnl_usd: f64,
            unrealized_pnl_usd: f64,
            opening_unmarked_positions: usize,
            unmarked_positions: usize,
        }

        let key = |market: &str, id: &str| match by {
            GroupBy::Market => market.to_owned(),
            _ => id.to_owned(),
        };
        let mut orders = BTreeMap::new();
        let mut positions = BTreeMap::new();
        let mut groups = BTreeMap::<String, Group>::new();
        let Some((since, until)) = self.bounds else {
            return Vec::new();
        };
        for &(ts, event) in &self.events[..self.index(until, true)] {
            match &event.kind {
                EventKind::OrderPlaced(order) => {
                    orders.insert(order.order_id.as_str(), order.market.as_str());
                }
                EventKind::OrderFilled {
                    order_id,
                    position_id,
                    fee_usd,
                    ..
                } => {
                    let market = orders.get(order_id.as_str()).copied().unwrap_or("unknown");
                    positions.insert(position_id.as_str(), market);
                    if ts >= since {
                        groups.entry(key(market, position_id)).or_default().fees_usd += fee_usd;
                    }
                }
                EventKind::PositionClosed(close) | EventKind::PositionPartiallyClosed(close)
                    if ts >= since =>
                {
                    let market = positions
                        .get(close.position_id.as_str())
                        .copied()
                        .unwrap_or("unknown");
                    let group = groups.entry(key(market, &close.position_id)).or_default();
                    group.realized_pnl_usd += close.pnl_usd;
                    group.fees_usd += close.fee_usd;
                }
                _ => {}
            }
        }
        if let Some(run) = self.snapshot(since, false) {
            for position in run.positions.values() {
                let group = groups
                    .entry(key(&position.order.market, &position.id))
                    .or_default();
                match mark_position(self.tape, position, since, false) {
                    Some(pnl) => group.opening_unrealized_pnl_usd += pnl,
                    None => group.opening_unmarked_positions += 1,
                }
            }
        }
        if let Some((ts, run, _)) = ending {
            for position in run.positions.values() {
                let group = groups
                    .entry(key(&position.order.market, &position.id))
                    .or_default();
                match mark_position(self.tape, position, *ts, true) {
                    Some(pnl) => group.unrealized_pnl_usd += pnl,
                    None => group.unmarked_positions += 1,
                }
            }
        }
        let key_field = if matches!(by, GroupBy::Market) {
            "market"
        } else {
            "positionId"
        };
        groups
            .into_iter()
            .map(|(key, group)| {
                let mut value = json!(group);
                value[key_field] = json!(key);
                value
            })
            .collect()
    }

    fn day_groups(&self, opening: Option<Valuation>) -> Vec<Value> {
        let mut previous = opening.map(|value| value.equity_usd);
        let mut next_event = self.bounds.map_or(0, |(since, _)| self.index(since, false));
        self.equity_points(Interval::Day)
            .into_iter()
            .map(|point| {
                let end = self.index(point.ts, true);
                let mut activity = Activity::default();
                for (_, event) in &self.events[next_event..end] {
                    activity.record(&event.kind);
                }
                next_event = end;
                let (capital, rate) =
                    capital_and_return(previous, Some(point.value.equity_usd), &activity);
                let mut row = json!(activity);
                row["day"] = json!(point.ts.date_naive().to_string());
                row["openingEquityUsd"] = json!(previous);
                row["unrealizedPnlUsd"] = json!(point.value.unrealized_pnl_usd);
                row["unmarkedPositions"] = json!(point.value.unmarked_positions);
                row["balanceUsd"] = json!(point.value.balance_usd);
                row["equityUsd"] = json!(point.value.equity_usd);
                row["capitalInUsd"] = json!(capital);
                row["returnPct"] = json!(rate);
                previous = Some(point.value.equity_usd);
                row
            })
            .collect()
    }

    pub fn equity(&self, interval: Interval) -> Value {
        json!(self.equity_points(interval))
    }

    fn equity_points(&self, interval: Interval) -> Vec<EquityPoint> {
        let Some((since, until)) = self.bounds else {
            return Vec::new();
        };
        let step = interval.duration();
        let day = midnight(since.date_naive());
        let elapsed = since.signed_duration_since(day).num_seconds();
        let start = day + Duration::seconds(elapsed / step.num_seconds() * step.num_seconds());
        let mut boundary = start.checked_add_signed(step);
        let times = std::iter::from_fn(move || {
            let next = boundary?;
            if next > until {
                return None;
            }
            boundary = next.checked_add_signed(step);
            Some(next - TimeDelta::nanoseconds(1))
        })
        .chain(std::iter::once(until));
        self.equity_at(times).collect()
    }

    fn equity_at(
        &self,
        times: impl IntoIterator<Item = Time>,
    ) -> impl Iterator<Item = EquityPoint> {
        let mut book = PaperBook::default();
        let mut previous = 0;
        times.into_iter().filter_map(move |ts| {
            let index = self.index(ts, true);
            fold_into(
                &mut book,
                self.events[previous..index].iter().map(|&(_, event)| event),
            );
            previous = index;
            let run = book.accounts.get(self.account)?.runs.get(&self.run.id)?;
            Some(EquityPoint {
                ts,
                value: valuation(run, self.tape, ts, true),
            })
        })
    }

    pub fn stats(&self) -> Value {
        let activity = self.activity();
        let (capital, rate) = self.capital_and_return(&activity);
        let mut submitted = BTreeSet::new();
        let mut filled = BTreeSet::new();
        let mut not_filled = BTreeSet::new();
        let mut slippage = 0.0;
        let mut liquidations = 0;
        for (_, event) in self.selected() {
            match &event.kind {
                EventKind::OrderPlaced(order) => {
                    submitted.insert(&order.order_id);
                }
                EventKind::OrderRejected { order_id, .. } => {
                    submitted.insert(order_id);
                    not_filled.insert(order_id);
                }
                EventKind::OrderFilled {
                    order_id,
                    fill_slippage_usd,
                    ..
                } => {
                    filled.insert(order_id);
                    slippage += fill_slippage_usd;
                }
                EventKind::OrderCancelled { order_id }
                | EventKind::OrderNotFilled { order_id, .. } => {
                    not_filled.insert(order_id);
                }
                EventKind::PositionClosed(close) if close.close_type == CloseType::Liquidation => {
                    liquidations += 1;
                }
                _ => {}
            }
        }
        let outcomes = self.outcomes();
        let wins: Vec<_> = outcomes
            .iter()
            .filter(|(pnl, _)| *pnl > 0.0)
            .map(|(pnl, _)| *pnl)
            .collect();
        let losses: Vec<_> = outcomes
            .iter()
            .filter(|(pnl, _)| *pnl < 0.0)
            .map(|(pnl, _)| *pnl)
            .collect();
        let mut holds: Vec<_> = outcomes.iter().map(|(_, hold)| *hold).collect();
        holds.sort_by(f64::total_cmp);
        let (drawdown, drawdown_pct) = self.drawdown();
        json!({
            "tradesSubmitted": submitted.len(),
            "fills": filled.len(),
            "nonFills": not_filled.difference(&filled).count(),
            "startingCapitalUsd": self.run.starting_capital_usd,
            "capitalInUsd": capital,
            "returnPct": rate,
            "maxDrawdownUsd": drawdown,
            "maxDrawdownPct": drawdown_pct,
            "closedPositions": outcomes.len(),
            "winRatePct": (!outcomes.is_empty()).then(|| 100.0 * wins.len() as f64 / outcomes.len() as f64),
            "averageWinUsd": average(&wins),
            "averageLossUsd": average(&losses),
            "holdTime": {
                "averageSeconds": average(&holds),
                "medianSeconds": median(&holds),
                "distribution": [
                    {"minSeconds": 0, "maxSecondsExclusive": 60, "count": holds.iter().filter(|&&s| s < 60.0).count()},
                    {"minSeconds": 60, "maxSecondsExclusive": 3600, "count": holds.iter().filter(|&&s| (60.0..3600.0).contains(&s)).count()},
                    {"minSeconds": 3600, "maxSecondsExclusive": 86400, "count": holds.iter().filter(|&&s| (3600.0..86400.0).contains(&s)).count()},
                    {"minSeconds": 86400, "maxSecondsExclusive": null, "count": holds.iter().filter(|&&s| s >= 86400.0).count()},
                ],
            },
            "feesUsd": activity.fees_usd,
            "liquidations": liquidations,
            "fillSlippageUsd": slippage,
        })
    }

    fn outcomes(&self) -> Vec<(f64, f64)> {
        let Some((since, until)) = self.bounds else {
            return Vec::new();
        };
        let mut positions = BTreeMap::new();
        let mut outcomes = Vec::new();
        for &(ts, event) in &self.events[..self.index(until, true)] {
            match &event.kind {
                EventKind::OrderFilled {
                    position_id,
                    fee_usd,
                    ..
                } => {
                    positions.insert(position_id, (ts, -*fee_usd));
                }
                EventKind::PositionPartiallyClosed(close) => {
                    if let Some((_, pnl)) = positions.get_mut(&close.position_id) {
                        *pnl += close.pnl_usd - close.fee_usd;
                    }
                }
                EventKind::PositionClosed(close) => {
                    if let Some((opened, pnl)) = positions.remove(&close.position_id)
                        && ts >= since
                    {
                        let hold = ts.signed_duration_since(opened).as_seconds_f64();
                        outcomes.push((pnl + close.pnl_usd - close.fee_usd, hold));
                    }
                }
                _ => {}
            }
        }
        outcomes
    }

    fn drawdown(&self) -> (Option<f64>, Option<f64>) {
        let Some((since, until)) = self.bounds else {
            return (None, None);
        };
        let Some(opening) = self.opening() else {
            return (None, None);
        };
        let mut times = BTreeSet::from([until]);
        times.extend(self.selected().iter().map(|(ts, _)| *ts));
        let markets: BTreeSet<_> = self.events[..self.index(until, true)]
            .iter()
            .filter_map(|(_, event)| match &event.kind {
                EventKind::OrderPlaced(order) => Some(order.market.as_str()),
                _ => None,
            })
            .collect();
        for market in markets {
            if let Some(writes) = self.tape.markets.get(market) {
                let first = writes.partition_point(|&(ts, _, _)| ts < since);
                let last = writes.partition_point(|&(ts, _, _)| ts <= until);
                times.extend(writes[first..last].iter().map(|&(ts, _, _)| ts));
            }
        }
        let mut peak = opening.equity_usd;
        let mut drawdown: f64 = 0.0;
        let mut drawdown_pct: f64 = 0.0;
        let mut flows = Activity::default();
        let mut events = self.selected().iter().peekable();
        for point in self.equity_at(times) {
            while let Some((_, event)) = events.next_if(|(ts, _)| *ts <= point.ts) {
                flows.record(&event.kind);
            }
            let value = point.value.equity_usd - flows.funded_usd + flows.withdrawn_usd;
            peak = peak.max(value);
            drawdown = drawdown.max(peak - value);
            if peak > 0.0 {
                drawdown_pct = drawdown_pct.max(100.0 * (peak - value) / peak);
            }
        }
        (Some(drawdown), (peak > 0.0).then_some(drawdown_pct))
    }
}

fn average(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

fn median(sorted: &[f64]) -> Option<f64> {
    let middle = sorted.len() / 2;
    let right = *sorted.get(middle)?;
    let left = sorted[(sorted.len() - 1) / 2];
    Some((left + right) / 2.0)
}

pub fn compare_reports<'a>(reports: impl IntoIterator<Item = &'a Report<'a>>) -> Value {
    json!(
        reports
            .into_iter()
            .map(|report| {
                let mut row = report.stats();
                row["mode"] = json!("paper");
                row["account"] = json!(report.account);
                row["runId"] = json!(report.run.id);
                row
            })
            .collect::<Vec<_>>()
    )
}

// The default entry points also support callers that already have a folded book.
pub fn pnl(book: &PaperBook, events: &[Event]) -> Value {
    default_report(book, events, |report| report.pnl(None)).unwrap_or(Value::Null)
}

pub fn equity(book: &PaperBook, events: &[Event]) -> Value {
    default_report(book, events, |report| report.equity(Interval::Day)).unwrap_or_else(|| json!([]))
}

pub fn stats(book: &PaperBook, events: &[Event]) -> Value {
    default_report(book, events, |report| report.stats()).unwrap_or(Value::Null)
}

pub fn compare(book: &PaperBook, events: &[Event]) -> Value {
    let tape = PriceTape::default();
    let Some((account, _)) = sole_account(book) else {
        return json!([]);
    };
    let as_of = latest_timestamp(events, account);
    let reports: Vec<_> = book.accounts[account]
        .runs
        .values()
        .filter_map(|run| Report::new(account, run, events, &tape, Window::default(), as_of).ok())
        .collect();
    compare_reports(&reports)
}

fn default_report(
    book: &PaperBook,
    events: &[Event],
    render: impl FnOnce(&Report<'_>) -> Value,
) -> Option<Value> {
    let tape = PriceTape::default();
    let (account, run) = sole_account(book)?;
    let as_of = latest_timestamp(events, account);
    let report = Report::new(account, run, events, &tape, Window::default(), as_of).ok()?;
    Some(render(&report))
}

fn sole_account(book: &PaperBook) -> Option<(&str, &Run)> {
    let mut accounts = book.accounts.keys();
    let account = accounts.next()?;
    if accounts.next().is_some() {
        return None;
    }
    Some((account, book.current_run(account)?))
}

fn latest_timestamp(events: &[Event], account: &str) -> Time {
    events
        .iter()
        .filter(|event| event.account == account)
        .filter_map(|event| timestamp(&event.ts).ok())
        .max()
        .unwrap_or_default()
}

pub struct Export {
    pub journal: Vec<Value>,
    pub fills: Vec<Value>,
    pub closed_positions: Vec<Value>,
    pub equity: Vec<Value>,
}

impl Report<'_> {
    pub fn export(&self) -> Export {
        let selected = self.selected();
        let mut result = Export {
            journal: selected.iter().map(|(_, event)| json!(event)).collect(),
            fills: Vec::new(),
            closed_positions: Vec::new(),
            equity: self
                .equity_points(Interval::Day)
                .into_iter()
                .map(|point| {
                    let mut row = json!(point);
                    row["account"] = json!(self.account);
                    row["runId"] = json!(self.run.id);
                    row
                })
                .collect(),
        };
        if selected.is_empty() {
            return result;
        }
        let start = self.index(self.bounds.expect("selected events have bounds").0, false);
        let mut orders = BTreeMap::new();
        let mut positions = BTreeMap::new();
        for (index, (ts, event)) in self.events[..start + selected.len()].iter().enumerate() {
            match &event.kind {
                EventKind::OrderPlaced(order) => {
                    orders.insert(&order.order_id, order);
                }
                EventKind::OrderFilled {
                    order_id,
                    position_id,
                    price,
                    ..
                } => {
                    let order = orders.get(order_id).copied();
                    positions.insert(position_id, (*ts, *price, order));
                    if index >= start {
                        let mut row = json!(event);
                        if let Some(order) = order {
                            row["market"] = json!(order.market);
                            row["side"] = json!(order.side);
                            row["referencePrice"] = json!(order.reference_price);
                        }
                        result.fills.push(row);
                    }
                }
                EventKind::PositionClosed(close) | EventKind::PositionPartiallyClosed(close)
                    if index >= start =>
                {
                    let mut row = json!(event);
                    if let Some((opened, entry, order)) = positions.get(&close.position_id) {
                        row["openedAt"] =
                            json!(opened.to_rfc3339_opts(SecondsFormat::AutoSi, true));
                        row["entryPrice"] = json!(entry);
                        row["holdSeconds"] =
                            json!(ts.signed_duration_since(*opened).as_seconds_f64());
                        if let Some(order) = order {
                            row["orderId"] = json!(order.order_id);
                            row["market"] = json!(order.market);
                            row["side"] = json!(order.side);
                        }
                    }
                    result.closed_positions.push(row);
                }
                _ => {}
            }
        }
        result
    }

    pub fn verify(&self) -> Value {
        let mut audits = Audit::default();
        let mut unchecked = BTreeSet::from([
            "The journal omits the historical market fee schedule for opens, user closes, TP, and SL.",
            "The journal alone cannot confirm oracle fills, trigger timing, or liquidation eligibility.",
            "Unknown event kinds skipped by the journal reader are outside this audit.",
        ]);
        let Some((since, until)) = self.bounds else {
            return json!({"ok": true, "eventsChecked": 0, "mismatches": [], "unchecked": ["The requested window does not overlap this run."]});
        };
        let mut orders = BTreeMap::new();
        let mut positions = BTreeMap::new();
        let mut balance = usd(0.0);
        let mut fees = 0.0;
        let mut realized = 0.0;
        for &(ts, event) in &self.events[..self.index(until, true)] {
            audits.event = (ts >= since).then_some(event);
            match &event.kind {
                EventKind::RunStarted { capital_usd, .. } => balance = usd(*capital_usd),
                EventKind::Funded { amount_usd } => balance += usd(*amount_usd),
                EventKind::Withdrawn { amount_usd } => balance -= usd(*amount_usd),
                EventKind::OrderPlaced(order) => {
                    orders.insert(&order.order_id, order);
                }
                EventKind::OrderCancelled { order_id }
                | EventKind::OrderNotFilled { order_id, .. }
                | EventKind::OrderRejected { order_id, .. } => {
                    orders.remove(order_id);
                }
                EventKind::OrderFilled {
                    order_id,
                    position_id,
                    price,
                    fee_usd,
                    ..
                } => {
                    let Some(order) = orders.remove(order_id) else {
                        if ts >= since {
                            audits.mismatch("orderId", json!("resting order"), "no resting order");
                        }
                        continue;
                    };
                    audits.fee(*fee_usd);
                    balance -= usd(*fee_usd);
                    if ts >= since {
                        fees += fee_usd;
                    }
                    positions.insert(
                        position_id,
                        AuditPosition {
                            entry: *price,
                            side: order.side,
                            collateral: order.collateral_usd,
                            leverage: order.leverage,
                            open_fee: *fee_usd,
                        },
                    );
                }
                EventKind::PositionClosed(close) | EventKind::PositionPartiallyClosed(close) => {
                    let Some(position) = positions.get_mut(&close.position_id) else {
                        if ts >= since {
                            audits.mismatch(
                                "positionId",
                                json!("open position"),
                                "no open position",
                            );
                        }
                        continue;
                    };
                    let mut pnl = close.pnl_usd;
                    let mut fee = close.fee_usd;
                    let partial = matches!(event.kind, EventKind::PositionPartiallyClosed(_));
                    let collateral = if partial {
                        close.collateral_usd
                    } else {
                        position.collateral
                    };
                    if ts >= since {
                        audits.number("collateralUsd", collateral, close.collateral_usd);
                        if partial && !(0.0 < collateral && collateral < position.collateral) {
                            audits.mismatch(
                                "collateralUsd",
                                json!(format!("between 0 and {}", position.collateral)),
                                collateral,
                            );
                        }
                    }
                    if let Some((derived_pnl, derived_fee)) = position.settlement(close, collateral)
                    {
                        pnl = derived_pnl;
                        fee = derived_fee;
                        if ts >= since {
                            audits.number("pnlUsd", pnl, close.pnl_usd);
                            audits.number("feeUsd", fee, close.fee_usd);
                        }
                    } else {
                        unchecked.insert("Cannot derive PnL for closes with nonpositive price, collateral, or leverage.");
                    }
                    if partial {
                        if position.collateral > 0.0 {
                            position.open_fee *=
                                (1.0 - collateral / position.collateral).clamp(0.0, 1.0);
                        }
                        position.collateral -= collateral;
                    } else {
                        positions.remove(&close.position_id);
                    }
                    if fee == close.fee_usd {
                        audits.fee(close.fee_usd);
                    }
                    balance += usd(pnl) - usd(fee);
                    if ts >= since {
                        fees += fee;
                        realized += pnl;
                    }
                }
                EventKind::LeverageChanged {
                    position_id,
                    leverage,
                    ..
                } => {
                    if let Some(position) = positions.get_mut(position_id) {
                        if event.intent.is_some() {
                            position.collateral = position.open_fee
                                + (position.collateral - position.open_fee) * position.leverage
                                    / leverage;
                        }
                        position.leverage = *leverage;
                    }
                }
                EventKind::MarginChanged {
                    position_id,
                    collateral_usd,
                    leverage,
                    ..
                } => {
                    if let Some(position) = positions.get_mut(position_id) {
                        if let Some(leverage) = leverage {
                            position.leverage = *leverage;
                        } else if event.intent.is_some() {
                            position.leverage = (position.collateral - position.open_fee)
                                * position.leverage
                                / (collateral_usd - position.open_fee);
                        }
                        position.collateral = *collateral_usd;
                    }
                }
                EventKind::Gap { .. } => {
                    unchecked
                        .insert("A recorded price gap leaves some oracle activity unavailable.");
                }
                EventKind::Unknown => {
                    unchecked.insert("The journal contains events this version cannot interpret.");
                }
                _ => {}
            }
        }
        audits.event = None;
        let balance = usd_display(&balance);
        if let Some(run) = self.snapshot(until, true) {
            audits.number("balanceUsd", balance, run.balance_usd);
            for (id, position) in positions {
                if let Some(recorded) = run.positions.get(id) {
                    let field = format!("positions.{id}.collateralUsd");
                    audits.number(&field, position.collateral, recorded.order.collateral_usd);
                    let field = format!("positions.{id}.leverage");
                    audits.number(&field, position.leverage, recorded.order.leverage);
                } else {
                    audits.mismatches.push(json!({"field": format!("positions.{id}"), "expected": "open", "actual": null}));
                }
            }
        } else {
            unchecked.insert("No folded run exists at the end of the window.");
        }
        let activity = self.activity();
        audits.number("realizedPnlUsd", realized, activity.realized_pnl_usd);
        audits.number("feesUsd", fees, activity.fees_usd);
        json!({
            "ok": audits.mismatches.is_empty(),
            "eventsChecked": self.selected().len(),
            "computed": {"balanceUsd": balance, "realizedPnlUsd": realized, "feesUsd": fees},
            "mismatches": audits.mismatches,
            "unchecked": unchecked,
        })
    }
}

struct AuditPosition {
    entry: f64,
    side: Side,
    collateral: f64,
    leverage: f64,
    open_fee: f64,
}

impl AuditPosition {
    fn settlement(&self, close: &Close, collateral: f64) -> Option<(f64, f64)> {
        if self.entry <= 0.0
            || close.price <= 0.0
            || collateral <= 0.0
            || self.collateral <= 0.0
            || self.leverage <= 0.0
        {
            return None;
        }
        let direction = if self.side == Side::Long { 1.0 } else { -1.0 };
        let price_return = direction * (close.price / self.entry - 1.0);
        let opening_fee_share = self.open_fee * (collateral / self.collateral).min(1.0);
        let margin = (collateral - opening_fee_share).max(0.0);
        if close.close_type == CloseType::Liquidation {
            // The two 5% components each round down to a whole USDC base unit.
            let fee = 2.0 * ((margin * 1e6).round() / 20.0).floor() / 1e6;
            return Some((fee - margin, fee));
        }
        let fee = close.fee_usd;
        let cap = MAX_PROFIT_MULTIPLE * margin;
        let pnl = (price_return * self.leverage * margin)
            .min(cap)
            .max(fee - margin);
        if close.close_type == CloseType::User {
            // Earlier user closes and reset settlements priced the gross collateral.
            let legacy = (price_return * self.leverage * collateral).min(cap);
            if (legacy - close.pnl_usd).abs() < (pnl - close.pnl_usd).abs() {
                return Some((legacy, fee));
            }
        }
        Some((pnl, fee))
    }
}

#[derive(Default)]
struct Audit<'a> {
    event: Option<&'a Event>,
    mismatches: Vec<Value>,
}

impl Audit<'_> {
    fn fee(&mut self, fee: f64) {
        if self.event.is_some() && (!fee.is_finite() || fee < 0.0) {
            self.mismatch("feeUsd", json!("nonnegative finite amount"), fee);
        }
    }

    fn number(&mut self, field: &str, expected: f64, actual: f64) {
        let tolerance = 1e-6 + 1e-12 * expected.abs().max(actual.abs());
        if !actual.is_finite() || !expected.is_finite() || (actual - expected).abs() > tolerance {
            self.mismatch(field, json!(expected), actual);
        }
    }

    fn mismatch(&mut self, field: &str, expected: Value, actual: impl Serialize) {
        let mut row = json!({"field": field, "expected": expected, "actual": actual});
        if let Some(event) = self.event {
            row["ts"] = json!(event.ts);
            row["kind"] = json!(event.kind)["kind"].clone();
            let keys = match &event.kind {
                EventKind::OrderFilled {
                    order_id,
                    position_id,
                    ..
                } => {
                    json!({"orderId": order_id, "positionId": position_id})
                }
                EventKind::PositionClosed(close) | EventKind::PositionPartiallyClosed(close) => {
                    json!({"positionId": close.position_id})
                }
                _ => json!({}),
            };
            row.as_object_mut()
                .expect("audit mismatch object")
                .extend(keys.as_object().expect("audit keys object").clone());
        }
        self.mismatches.push(row);
    }
}

#[cfg(test)]
mod tests;
