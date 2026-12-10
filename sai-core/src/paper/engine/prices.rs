use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, Write},
    path::PathBuf,
};

use chrono::{DateTime, FixedOffset, NaiveDate};
use serde::{Deserialize, Serialize};

use super::{PaperPaths, journal};
use crate::paths as managed_paths;

/// A Keeper oracle write as stored on disk, partitioned by UTC receipt date.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TapeWrite {
    pub token: u64,
    pub symbol: String,
    pub price: f64,
    pub block: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub block_ts: Option<DateTime<FixedOffset>>,
    pub seen_at: DateTime<FixedOffset>,
}

#[derive(Debug, Serialize)]
pub struct TapeDay {
    pub day: String,
    pub markets: BTreeMap<String, usize>,
    pub writes: usize,
}

fn path(paths: &PaperPaths, day: NaiveDate) -> PathBuf {
    paths.prices.join(format!("{day}.jsonl"))
}

pub fn read_prices(paths: &PaperPaths, day: NaiveDate) -> io::Result<Vec<TapeWrite>> {
    let mut writes = Vec::new();
    let file = journal::open_if_present(&path(paths, day))?.ok_or(io::ErrorKind::NotFound)?;
    scan(file, |write| writes.push(write))?;
    Ok(writes)
}

/// Read the latest mark for a token from one UTC receipt day.
pub fn latest_price_on_day(
    paths: &PaperPaths,
    day: NaiveDate,
    token: u64,
) -> io::Result<Option<TapeWrite>> {
    let Some(file) = journal::open_if_present(&path(paths, day))? else {
        return Ok(None);
    };
    let mut latest = None;
    scan(file, |write| {
        if write.token == token
            && write.price.is_finite()
            && write.price > 0.0
            && latest
                .as_ref()
                .is_none_or(|last| write.at_least_as_recent_as(last))
        {
            latest = Some(write);
        }
    })?;
    Ok(latest)
}

pub fn list_prices(paths: &PaperPaths) -> io::Result<Vec<TapeDay>> {
    let mut days = Vec::new();
    for day in price_days(paths)? {
        let Some(file) = journal::open_if_present(&path(paths, day))? else {
            continue;
        };
        let mut counts = TapeDay {
            day: day.to_string(),
            markets: BTreeMap::new(),
            writes: 0,
        };
        scan(file, |write| {
            *counts.markets.entry(write.symbol).or_default() += 1;
            counts.writes += 1;
        })?;
        days.push(counts);
    }
    Ok(days)
}

pub fn latest_prices<'a>(
    paths: &PaperPaths,
    markets: &BTreeSet<&'a str>,
    market_tokens: Option<&BTreeMap<u64, u64>>,
) -> io::Result<BTreeMap<&'a str, TapeWrite>> {
    let mut latest = BTreeMap::<&str, TapeWrite>::new();
    if markets.is_empty() {
        return Ok(latest);
    }
    let markets = markets
        .iter()
        .map(|&market| {
            let token = match market.parse::<u64>() {
                Ok(id) => Some(
                    market_tokens
                        .and_then(|tokens| tokens.get(&id))
                        .copied()
                        .ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!("Cannot reset because Keeper returned no oracle token mapping for market {market}."),
                            )
                        })?,
                ),
                Err(_) => None,
            };
            Ok((market, token))
        })
        .collect::<io::Result<Vec<_>>>()?;
    for day in price_days(paths)? {
        let path = path(paths, day);
        let Some(file) = journal::open_if_present(&path)? else {
            continue;
        };
        scan(file, |write| {
            if !write.price.is_finite() || write.price <= 0.0 {
                return;
            }
            for &(market, token) in &markets {
                let matches = match token {
                    Some(token) => token == write.token,
                    None => write.symbol.eq_ignore_ascii_case(market),
                };
                if matches
                    && latest
                        .get(market)
                        .is_none_or(|last| write.at_least_as_recent_as(last))
                {
                    latest.insert(market, write.clone());
                }
            }
        })
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))?;
    }
    Ok(latest)
}

impl TapeWrite {
    pub fn at_least_as_recent_as(&self, last: &Self) -> bool {
        self.block
            .cmp(&last.block)
            .then_with(|| match (self.block_ts, last.block_ts) {
                (Some(current), Some(previous)) => current.cmp(&previous),
                _ => self.seen_at.cmp(&last.seen_at),
            })
            .is_ge()
    }
}

fn price_days(paths: &PaperPaths) -> io::Result<Vec<NaiveDate>> {
    let entries = match fs::read_dir(&paths.prices) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    let mut days = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(day) = name
            .to_str()
            .and_then(|name| name.strip_suffix(".jsonl"))
            .and_then(|date| date.parse::<NaiveDate>().ok())
        else {
            continue;
        };
        if name == format!("{day}.jsonl").as_str() {
            days.push(day);
        }
    }
    days.sort_unstable();
    Ok(days)
}

/// Read complete lines and return the byte offset after the last one.
pub fn scan(file: File, mut write: impl FnMut(TapeWrite)) -> io::Result<u64> {
    let mut reader = BufReader::new(file);
    let mut offset = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        let len = reader.read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            return Ok(offset);
        }
        write(serde_json::from_slice(&line)?);
        offset += len as u64;
    }
}

#[derive(Default)]
pub(super) struct PriceStore {
    file: Option<(NaiveDate, File)>,
    latest: BTreeMap<u64, u64>,
}

impl PriceStore {
    /// Return the new writes in subscription order. Reconnects send a snapshot
    /// first, so a token can repeat the latest write.
    pub fn record(
        &mut self,
        paths: &PaperPaths,
        day: NaiveDate,
        writes: Vec<TapeWrite>,
    ) -> io::Result<Vec<TapeWrite>> {
        if writes.is_empty() {
            return Ok(writes);
        }
        // Keeper can repeat a quiet market's last write from any prior day.
        if self.file.is_none() {
            for stored_day in price_days(paths)? {
                if stored_day != day
                    && let Some(file) = journal::open_if_present(&path(paths, stored_day))?
                {
                    scan(file, |write| {
                        self.remember(&write);
                    })?;
                }
            }
        }
        if self.file.as_ref().is_none_or(|(open, _)| *open != day) {
            managed_paths::managed(&paths.prices)?;
            let file = journal::open_for_append(&path(paths, day))?;
            let complete = scan(file.try_clone()?, |write| {
                self.remember(&write);
            })?;
            if file.metadata()?.len() != complete {
                file.set_len(complete)?;
            }
            self.file = Some((day, file));
        }
        let writes: Vec<_> = writes
            .into_iter()
            .filter(|write| self.remember(write))
            .collect();
        if !writes.is_empty() {
            let (_, file) = self.file.as_mut().expect("price file open");
            let mut lines = Vec::new();
            for write in &writes {
                serde_json::to_writer(&mut lines, write)?;
                lines.push(b'\n');
            }
            journal::seek_append(file)?;
            file.write_all(&lines)?;
            file.sync_data()?;
        }
        Ok(writes)
    }

    fn remember(&mut self, write: &TapeWrite) -> bool {
        let block = self.latest.entry(write.token).or_default();
        if write.block <= *block {
            return false;
        }
        *block = write.block;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WRITES: &str = include_str!("oracle.jsonl");

    #[test]
    fn price_store_repairs_torn_lines_and_skips_reconnect_snapshots() {
        let home = tempfile::tempdir().unwrap();
        let paths = PaperPaths::new(home.path());
        let writes: Vec<TapeWrite> = WRITES
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let day = writes[0].seen_at.date_naive();

        assert!(list_prices(&paths).unwrap().is_empty());
        let mut store = PriceStore::default();
        assert_eq!(
            store.record(&paths, day, writes[..1].to_vec()).unwrap(),
            writes[..1]
        );
        drop(store);

        let mut file = journal::open_for_append(&path(&paths, day)).unwrap();
        file.write_all(b"{\"token\":").unwrap();
        assert_eq!(read_prices(&paths, day).unwrap(), writes[..1]);

        let mut store = PriceStore::default();
        assert_eq!(
            store.record(&paths, day, writes.clone()).unwrap(),
            writes[1..]
        );
        assert_eq!(read_prices(&paths, day).unwrap(), writes);
        let days = list_prices(&paths).unwrap();
        assert_eq!(days.len(), 1);
        assert_eq!(days[0].day, day.to_string());
        assert_eq!(days[0].writes, 2);
        assert_eq!(
            days[0].markets,
            [("BTC".into(), 1), ("ETH".into(), 1)].into()
        );
    }

    #[test]
    fn restart_skips_a_quiet_markets_write_from_an_older_day() {
        let home = tempfile::tempdir().unwrap();
        let paths = PaperPaths::new(home.path());
        let writes: Vec<TapeWrite> = WRITES
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let day = writes[0].seen_at.date_naive();
        let mut store = PriceStore::default();
        store.record(&paths, day, vec![writes[0].clone()]).unwrap();
        store
            .record(&paths, day.succ_opt().unwrap(), vec![writes[1].clone()])
            .unwrap();
        drop(store);

        let mut restarted = PriceStore::default();
        let later = day + chrono::Days::new(3);
        assert!(restarted.record(&paths, later, writes).unwrap().is_empty());
        assert_eq!(
            list_prices(&paths)
                .unwrap()
                .iter()
                .map(|day| day.writes)
                .sum::<usize>(),
            2
        );
    }
}
