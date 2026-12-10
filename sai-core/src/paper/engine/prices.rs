use std::{
    collections::BTreeMap,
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

pub fn list_prices(paths: &PaperPaths) -> io::Result<Vec<TapeDay>> {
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
        let mut counts = TapeDay {
            day: day.to_string(),
            markets: BTreeMap::new(),
            writes: 0,
        };
        let Some(file) = journal::open_if_present(&entry.path())? else {
            continue;
        };
        scan(file, |write| {
            *counts.markets.entry(write.symbol).or_default() += 1;
            counts.writes += 1;
        })?;
        days.push(counts);
    }
    days.sort_by(|left, right| left.day.cmp(&right.day));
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
    latest: BTreeMap<u64, (u64, Vec<f64>)>,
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
        // The first snapshot after UTC midnight can still contain yesterday's writes.
        if self.file.is_none()
            && let Some(yesterday) = day.pred_opt()
            && let Some(file) = journal::open_if_present(&path(paths, yesterday))?
        {
            scan(file, |write| {
                self.remember(&write);
            })?;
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
            file.write_all(&lines)?;
            file.sync_data()?;
        }
        Ok(writes)
    }

    pub fn is_new(&self, write: &TapeWrite) -> bool {
        self.latest.get(&write.token).is_none_or(|(block, prices)| {
            write.block > *block || (write.block == *block && !prices.contains(&write.price))
        })
    }

    fn remember(&mut self, write: &TapeWrite) -> bool {
        if !self.is_new(write) {
            return false;
        }
        let (block, prices) = self.latest.entry(write.token).or_default();
        if write.block > *block {
            *block = write.block;
            prices.clear();
        }
        prices.push(write.price);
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
}
