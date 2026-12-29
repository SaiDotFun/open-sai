use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use regex::{Captures, Regex};

use super::Output;

static TIMESTAMP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b20\d\d-\d\d-\d\dT[0-9:.]+(?:Z|\+00:00)").unwrap());
static INTENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b\d{8}T\d{9}Z_[0-9A-HJKMNP-TV-Z]{16}\b").unwrap());
static NONCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"_sai_query=[^& ]+").unwrap());
static ORACLE_CLOCK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<MARK-(MILLIS|SECONDS):(-?\d+)>").unwrap());
static DURATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"("(?:durationMs|elapsedMs|sourceAgeSeconds)"\s*:\s*)-?\d+(?:\.\d+)?|\b\d+ ?ms\b"#)
        .unwrap()
});
static OVERVIEW_AGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\(-?[\d.,]+(?:e[+-]\d+)? s\)").unwrap());
static LOG_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""(pid)"\s*:\s*(\d+)|"(runId|commandId|callId|endpointId)"\s*:\s*"([0-9a-fA-F-]{12,36}|h1_[0-9a-f]{64})""#).unwrap()
});
static VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bv?\d+\.\d+\.\d+(?:-rc\.\d+)?\b").unwrap());
static LOG_DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b20\d\d-\d\d-\d\d\.(cli|mcp)\.jsonl\b").unwrap());

#[derive(Clone)]
pub(crate) struct Names {
    pub(crate) binary: PathBuf,
    replacements: Vec<(&'static str, String)>,
    now: DateTime<Utc>,
}

impl Names {
    pub(crate) fn new(home: &Path, binary: PathBuf, http: String, ws: String) -> Self {
        let now = Utc::now();
        let clock = |time: DateTime<Utc>, precision| time.to_rfc3339_opts(precision, false);
        Self {
            replacements: vec![
                (
                    "<HARNESS>",
                    std::env::current_exe().unwrap().display().to_string(),
                ),
                ("<BIN>", binary.display().to_string()),
                ("<BIN-DIR>", binary.parent().unwrap().display().to_string()),
                ("<PATH-SAI>", home.join("bin/sai").display().to_string()),
                ("<HOME>", home.display().to_string()),
                ("<HTTP>", http),
                ("<WS>", ws),
                (
                    "<SCOPE>",
                    "/parity/00000000000000000000000000000000".to_owned(),
                ),
                (
                    "<NEAR-EXPIRY>",
                    clock(now + Duration::minutes(3030), SecondsFormat::Secs),
                ),
                (
                    "<OVERVIEW-EXPIRY>",
                    clock(now + Duration::minutes(2970), SecondsFormat::Secs),
                ),
                (
                    "<RISK-TIME>",
                    clock(now - Duration::seconds(3), SecondsFormat::Secs),
                ),
                (
                    "<MARK-TIME>",
                    clock(now - Duration::seconds(20), SecondsFormat::Secs),
                ),
                (
                    "<STALE-MARK-TIME>",
                    clock(now - Duration::seconds(420), SecondsFormat::Secs),
                ),
                ("<CLOCK>", clock(now, SecondsFormat::Millis)),
            ],
            binary,
            now,
        }
    }

    pub(crate) fn expand(&self, value: &str) -> String {
        let text = self
            .replacements
            .iter()
            .rev()
            .fold(value.to_owned(), |text, (label, actual)| {
                text.replace(label, actual)
            });
        let text = text.replace("<DATE>", &self.now.date_naive().to_string());
        ORACLE_CLOCK
            .replace_all(&text, |m: &Captures<'_>| {
                let delta: i64 = m[2].parse().unwrap();
                let seconds = self.now.timestamp() - 20 + delta;
                if &m[1] == "MILLIS" {
                    seconds * 1000
                } else {
                    seconds
                }
                .to_string()
            })
            .into_owned()
    }

    fn text(&self, value: &str) -> String {
        let mut text = value.to_owned();
        for (label, actual) in &self.replacements[..self.replacements.len() - 1] {
            text = text.replace(actual, label);
        }
        TIMESTAMP
            .replace_all(&text, |m: &Captures<'_>| {
                let stamp = &m[0];
                if DateTime::parse_from_rfc3339(stamp).is_ok_and(|time| {
                    (time.with_timezone(&Utc) - self.now).num_seconds().abs() < 90
                }) {
                    "<CLOCK>".to_owned()
                } else {
                    stamp.to_owned()
                }
            })
            .into_owned()
    }

    pub(crate) fn request(&self, value: &str) -> String {
        NONCE
            .replace_all(
                &INTENT.replace_all(&self.text(value), "<INTENT>"),
                "_sai_query=<NONCE>",
            )
            .into_owned()
    }

    pub(crate) fn intent(value: &str) -> Option<&str> {
        INTENT.find(value).map(|m| m.as_str())
    }

    pub(crate) fn output(&self, value: &str) -> String {
        let tables;
        let value = if value.contains("(Age)") {
            tables = age_tables(value);
            tables.as_str()
        } else {
            value
        };
        let value = INTENT
            .replace_all(&self.text(value), "<INTENT>")
            .into_owned();
        let value = LOG_DATE.replace_all(&value, "<DATE>.$1.jsonl");
        let version = env!("CARGO_PKG_VERSION");
        // Preserve peer and fixture versions, including release tags and update targets.
        let value = VERSION.replace_all(&value, |m: &Captures<'_>| {
            if &m[0] == version {
                "<VERSION>".to_owned()
            } else {
                m[0].to_owned()
            }
        });
        let value = DURATION.replace_all(&value, "${1}<DURATION>");
        let value = OVERVIEW_AGE.replace_all(&value, "(<AGE> s)");
        let mut ids = HashMap::<String, HashMap<String, usize>>::new();
        LOG_ID
            .replace_all(&value, |m: &Captures<'_>| {
                let (name, raw) = if let Some(pid) = m.get(1) {
                    (pid.as_str(), &m[2])
                } else {
                    (&m[3], &m[4])
                };
                let group = ids.entry(name.to_owned()).or_default();
                let next = group.len() + 1;
                let id = group.entry(raw.to_owned()).or_insert(next);
                format!(r#""{name}":"<{name} {id}>""#)
            })
            .into_owned()
    }
}

// A rounded age can lose a digit. Validate alignment before dropping the
// variable padding and rule width of tables whose last column includes ages.
fn age_tables(text: &str) -> String {
    let mut lines: Vec<_> = text.split('\n').collect();
    for index in 2..lines.len() {
        if !lines[index - 2].trim_end().ends_with("(Age)") || !OVERVIEW_AGE.is_match(lines[index]) {
            continue;
        }
        let header = lines[index - 2];
        let rule = lines[index - 1];
        assert!(rule.starts_with("  ─") && rule[2..].chars().all(|c| c == '─'));
        assert_eq!(header.chars().count(), rule.chars().count(), "{header}");
        lines[index - 2] = header.trim_end();
        lines[index - 1] = "  <AGE-RULE>";
        for row in lines[index..]
            .iter_mut()
            .take_while(|row| row.contains(" │ "))
        {
            assert_eq!(row.chars().count(), header.chars().count(), "{row}");
            *row = row.trim_end();
        }
    }
    lines.join("\n")
}

pub(crate) fn assert_output(index: usize, expected: &Output, actual: &Output) {
    assert_eq!(
        expected.exit, actual.exit,
        "exit status from invocation {index}"
    );
    for (stream, left, right) in [
        ("stdout", &expected.stdout, &actual.stdout),
        ("stderr", &expected.stderr, &actual.stderr),
    ] {
        if left != right {
            let line = left
                .lines()
                .zip(right.lines())
                .position(|(a, b)| a != b)
                .unwrap_or_else(|| left.lines().count().min(right.lines().count()));
            let expected = left.lines().nth(line).unwrap_or_default();
            let actual = right.lines().nth(line).unwrap_or_default();
            let column = expected
                .chars()
                .zip(actual.chars())
                .position(|(a, b)| a != b)
                .unwrap_or_else(|| expected.chars().count().min(actual.chars().count()));
            let excerpt = |value: &str| {
                value
                    .chars()
                    .skip(column.saturating_sub(35))
                    .take(140)
                    .collect::<String>()
            };
            panic!(
                "{stream} from invocation {index}, line {}, column {}\nexpected: {:?}\nactual: {:?}",
                line + 1,
                column + 1,
                excerpt(expected),
                excerpt(actual),
            );
        }
    }
}
