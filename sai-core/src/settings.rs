//! Resolve settings shared by the CLI and MCP server.

mod edit;
mod home;
mod hostname;
mod toml;

use std::{
    env,
    ffi::{OsStr, OsString},
    fmt,
    io::{self, Read},
    path::{Path, PathBuf},
};

use serde_json::{Value, json};
use toml_edit::{Item, TomlError};

use crate::{endpoint::Endpoint, files::open_regular, log};
use toml::ParsedDocument;

pub const FILE_NAME: &str = "config.toml";
pub(crate) const MAINNET_HTTP: &str = "https://sai-keeper.nibiru.fi/query";
const MAINNET_WS: &str = "wss://sai-keeper.nibiru.fi/query";
const MAINNET_LCD: &str = "https://lcd.nibiru.fi";
const DEFAULT_KEEP_DAYS: u64 = 14;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    KeeperEndpoint,
    KeeperWsEndpoint,
    LcdEndpoint,
    UpdateAuto,
    LogsEnabled,
    LogsKeepDays,
    TradeRequirePreview,
    PaperCapitalUsd,
    PaperRelayDelayBlocks,
    PaperEngineIdleMinutes,
}

pub const KEYS: [Key; 10] = [
    Key::KeeperEndpoint,
    Key::KeeperWsEndpoint,
    Key::LcdEndpoint,
    Key::UpdateAuto,
    Key::LogsEnabled,
    Key::LogsKeepDays,
    Key::TradeRequirePreview,
    Key::PaperCapitalUsd,
    Key::PaperRelayDelayBlocks,
    Key::PaperEngineIdleMinutes,
];

#[derive(Clone, Copy)]
enum Kind {
    Url([&'static str; 2]),
    Bool,
    Days,
    PaperCapital,
    PaperInteger(u64),
}

pub struct Setting {
    pub name: &'static str,
    pub env: Option<&'static str>,
    pub flag: Option<&'static str>,
    kind: Kind,
}

const HTTP: Kind = Kind::Url(["https", "http"]);
const WS: Kind = Kind::Url(["wss", "ws"]);
const SETTINGS: [Setting; KEYS.len()] = [
    Setting {
        name: "keeper.endpoint",
        env: Some("SAI_ENDPOINT"),
        flag: Some("--endpoint"),
        kind: HTTP,
    },
    Setting {
        name: "keeper.ws_endpoint",
        env: Some("SAI_WS_ENDPOINT"),
        flag: Some("--ws-endpoint"),
        kind: WS,
    },
    Setting {
        name: "lcd.endpoint",
        env: Some("SAI_LCD_ENDPOINT"),
        flag: Some("--lcd-endpoint"),
        kind: HTTP,
    },
    Setting {
        name: "update.auto",
        env: Some("SAI_UPDATE_AUTO"),
        flag: None,
        kind: Kind::Bool,
    },
    Setting {
        name: "logs.enabled",
        env: Some("SAI_LOG"),
        flag: None,
        kind: Kind::Bool,
    },
    Setting {
        name: "logs.keep_days",
        env: Some("SAI_LOG_KEEP_DAYS"),
        flag: None,
        kind: Kind::Days,
    },
    Setting {
        name: "trade.require_preview",
        env: Some("SAI_TRADE_REQUIRE_PREVIEW"),
        flag: None,
        kind: Kind::Bool,
    },
    Setting {
        name: "paper.capital_usd",
        env: None,
        flag: None,
        kind: Kind::PaperCapital,
    },
    Setting {
        name: "paper.relay_delay_blocks",
        env: None,
        flag: None,
        kind: Kind::PaperInteger(0),
    },
    Setting {
        name: "paper.engine_idle_minutes",
        env: None,
        flag: None,
        kind: Kind::PaperInteger(1),
    },
];

impl Key {
    pub const fn spec(self) -> &'static Setting {
        &SETTINGS[self as usize]
    }

    pub fn parse(name: &str) -> Result<Self, SettingsError> {
        find_key(name).ok_or_else(|| {
            SettingsError::invalid(format!(
                "Invalid value for 'KEY': unknown setting. Valid keys: {}",
                if name.starts_with("paper.") {
                    valid_keys_for(true)
                } else {
                    valid_keys()
                }
            ))
        })
    }

    pub fn parse_value(self, raw: &str) -> Result<Value, SettingsError> {
        let text = raw.trim();
        let name = self.spec().name;
        match self.spec().kind {
            Kind::Url(_) => self.check_url(raw),
            Kind::Bool => match parse_bool(text) {
                Some(value) => Ok(Value::Bool(value)),
                None => Err(SettingsError::invalid(format!(
                    "Invalid value for {name}: expected true or false"
                ))),
            },
            Kind::Days => {
                if text.is_empty() || !text.bytes().all(|c| c.is_ascii_digit()) {
                    return Err(SettingsError::invalid(format!(
                        "Invalid value for {name}: expected a whole number, 1 or more"
                    )));
                }
                let digits = text.trim_start_matches('0');
                if digits.is_empty() {
                    return Err(self.expected("a whole number, 1 or more"));
                }
                serde_json::from_str(digits).map_err(|_| self.expected("a whole number, 1 or more"))
            }
            Kind::PaperCapital
                if text
                    .strip_prefix(['+', '-'])
                    .unwrap_or(text)
                    .bytes()
                    .all(|byte| byte.is_ascii_digit()) =>
            {
                self.check_paper_integer(text.parse().ok(), 0)
            }
            Kind::PaperCapital => self.check_capital(text.parse().ok()),
            Kind::PaperInteger(min) => self.check_paper_integer(text.parse().ok(), min),
        }
    }

    pub fn default_value(self) -> Value {
        match self {
            Self::KeeperEndpoint => json!(MAINNET_HTTP),
            Self::KeeperWsEndpoint => Value::Null,
            Self::LcdEndpoint => json!(MAINNET_LCD),
            Self::UpdateAuto | Self::LogsEnabled => Value::Bool(true),
            Self::LogsKeepDays => json!(DEFAULT_KEEP_DAYS),
            Self::TradeRequirePreview => Value::Bool(false),
            Self::PaperCapitalUsd => json!(10_000),
            Self::PaperRelayDelayBlocks => json!(2),
            Self::PaperEngineIdleMinutes => json!(30),
        }
    }

    pub fn public_value(self, value: &Value) -> Value {
        if let (Kind::Url(_), Some(endpoint)) = (self.spec().kind, value.as_str()) {
            return json!(log::origin(endpoint));
        }
        value.clone()
    }

    fn section_and_name(self) -> (&'static str, &'static str) {
        self.spec()
            .name
            .split_once('.')
            .expect("setting has a section")
    }

    fn is_log(self) -> bool {
        matches!(self, Self::LogsEnabled | Self::LogsKeepDays)
    }

    pub fn is_paper(self) -> bool {
        matches!(self.spec().kind, Kind::PaperCapital | Kind::PaperInteger(_))
    }

    fn expected(self, expected: &str) -> SettingsError {
        let mut error = SettingsError::invalid(format!(
            "Invalid value for {}: expected {expected}",
            self.spec().name
        ));
        error.invalid_endpoint = matches!(self.spec().kind, Kind::Url(_));
        error
    }

    fn invalid_env_value(self) -> SettingsError {
        match self.spec().kind {
            Kind::Url([secure, plain]) => {
                self.expected(&format!("a URL starting with {secure}:// or {plain}://"))
            }
            Kind::Bool if self == Self::UpdateAuto => self.expected("true or false"),
            Kind::Bool => self.expected("true, false, yes, no, on, off, 1, or 0"),
            Kind::Days => self.expected("a whole number, 1 or more"),
            Kind::PaperCapital | Kind::PaperInteger(_) => {
                unreachable!("no paper environment override")
            }
        }
    }

    fn check_capital(self, value: Option<f64>) -> Result<Value, SettingsError> {
        value
            .filter(|value| (0.0..i64::MAX as f64).contains(value))
            .map(|value| json!(value))
            .ok_or_else(|| {
                self.expected("a finite, nonnegative USD amount in the signed 64-bit range")
            })
    }

    fn check_paper_integer(self, value: Option<u64>, min: u64) -> Result<Value, SettingsError> {
        value
            .filter(|value| *value >= min && *value <= i64::MAX as u64)
            .map(|value| json!(value))
            .ok_or_else(|| self.expected(&format!("a whole number from {min} to {}", i64::MAX)))
    }

    fn check_url(self, value: &str) -> Result<Value, SettingsError> {
        let Kind::Url(schemes) = self.spec().kind else {
            unreachable!()
        };
        let invalid = |reason| {
            SettingsError::endpoint(format!("Invalid value for {}: {reason}", self.spec().name))
        };
        if self != Self::LcdEndpoint && value.contains('#') {
            return Err(invalid("remove the URL fragment"));
        }
        if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(invalid("URL contains whitespace or control characters"));
        }
        if Endpoint::split(value).is_some_and(|url| {
            let (host, port) = url.host_port();
            let authority = url.authority.rsplit('@').next().unwrap_or_default();
            schemes.contains(&url.scheme.as_str())
                && !host.is_empty()
                && port.is_ok()
                && !url.authority.contains('\\')
                && (schemes[0] != "https" || hostname::valid_http_host(authority, &host))
                && (self != Self::KeeperWsEndpoint
                    || url
                        .authority
                        .rsplit_once('@')
                        .is_none_or(|(userinfo, _)| userinfo.contains(':')))
        }) {
            return Ok(json!(value));
        }
        Err(self.expected(&format!(
            "a URL starting with {}:// or {}://",
            schemes[0], schemes[1]
        )))
    }

    /// Validate server endpoints for diagnostics and registration repair.
    pub fn check_diagnostic_url(self, value: &str) -> Result<(), SettingsError> {
        if matches!(self.spec().kind, Kind::Url(_)) {
            self.check_url(value)?;
        }
        Ok(())
    }

    fn read_value(self, item: &Item, document: &ParsedDocument) -> Result<Value, SettingsError> {
        if self.is_paper()
            && item
                .span()
                .and_then(|span| document.oversized_number(&span))
                .is_some()
        {
            return Err(self.expected("a number with whole values in the signed 64-bit TOML range"));
        }
        match self.spec().kind {
            Kind::Url(_) => {
                self.check_url(item.as_str().ok_or_else(|| {
                    SettingsError::endpoint(self.expected("a URL string").message)
                })?)
            }
            Kind::Bool => item
                .as_bool()
                .map(Value::Bool)
                .ok_or_else(|| self.expected("true or false")),
            Kind::Days => {
                let oversized = item
                    .span()
                    .and_then(|span| document.oversized_number(&span));
                oversized
                    .filter(|value| !value.to_string().starts_with('-'))
                    .or_else(|| {
                        item.as_integer()
                            .filter(|&value| value >= 1)
                            .map(|value| json!(value))
                    })
                    .ok_or_else(|| self.expected("a whole number, 1 or more"))
            }
            Kind::PaperCapital => match item.as_integer() {
                Some(value) => self.check_paper_integer(value.try_into().ok(), 0),
                None => self.check_capital(item.as_float()),
            },
            Kind::PaperInteger(min) => self.check_paper_integer(
                item.as_integer().and_then(|value| value.try_into().ok()),
                min,
            ),
        }
    }
}

fn find_key(name: &str) -> Option<Key> {
    KEYS.into_iter().find(|key| key.spec().name == name)
}

pub fn valid_keys() -> String {
    valid_keys_for(false)
}

pub fn config_keys(paper: bool) -> impl Iterator<Item = Key> {
    KEYS.into_iter().filter(move |key| key.is_paper() == paper)
}

pub fn valid_keys_for(paper: bool) -> String {
    config_keys(paper)
        .map(|key| key.spec().name)
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn repr(text: &str) -> String {
    use fmt::Write;
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut result = String::from(quote);
    for c in text.chars() {
        match c {
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            '\\' => result.push_str("\\\\"),
            c if c == quote => {
                result.push('\\');
                result.push(c);
            }
            c if c.is_control() || (c != ' ' && c.is_whitespace()) => {
                let _ = match u32::from(c) {
                    code @ 0..=0xff => write!(result, "\\x{code:02x}"),
                    code @ 0x100..=0xffff => write!(result, "\\u{code:04x}"),
                    code => write!(result, "\\U{code:08x}"),
                };
            }
            c => result.push(c),
        }
    }
    result.push(quote);
    result
}

fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

#[derive(Clone, Debug)]
pub struct SettingsError {
    message: String,
    uneditable: bool,
    invalid_endpoint: bool,
    invalid_override: bool,
    malformed_toml: bool,
}

impl SettingsError {
    fn invalid(message: String) -> Self {
        Self {
            message,
            uneditable: false,
            invalid_endpoint: false,
            invalid_override: false,
            malformed_toml: false,
        }
    }

    fn endpoint(message: String) -> Self {
        Self {
            invalid_endpoint: true,
            ..Self::invalid(message)
        }
    }

    pub fn is_uneditable(&self) -> bool {
        self.uneditable
    }

    pub fn is_invalid_endpoint(&self) -> bool {
        self.invalid_endpoint
    }

    pub fn is_invalid_setting(&self) -> bool {
        self.invalid_endpoint || self.invalid_override
    }

    pub fn is_malformed_toml(&self) -> bool {
        self.malformed_toml
    }

    fn with_context(mut self, origin: &str) -> Self {
        self.message = format!("{origin}: {}", self.message);
        self
    }
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SettingsError {}

impl From<SettingsError> for crate::errors::SaiError {
    fn from(error: SettingsError) -> Self {
        if error.is_uneditable() {
            Self::usage(error.to_string())
        } else if error.is_invalid_setting() {
            Self {
                show_usage: false,
                ..Self::usage(error.to_string())
            }
        } else {
            Self::new(crate::errors::Code::InvalidRequest, error.to_string())
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Source {
    Flag,
    Env,
    File,
    Default,
    Derived,
    Invalid,
}

impl Source {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Flag => "flag",
            Self::Env => "env",
            Self::File => "file",
            Self::Default => "default",
            Self::Derived => "derived",
            Self::Invalid => "invalid",
        }
    }
}

/// A snapshot of SAI_HOME and the registry's environment variables.
#[derive(Clone)]
pub struct Environment {
    pub home: PathBuf,
    values: [Option<OsString>; KEYS.len()],
}

impl Environment {
    pub fn new(home: PathBuf, get: impl Fn(&str) -> Option<String>) -> Self {
        Self::from_os(home, |name| get(name).map(OsString::from))
    }

    fn from_os(home: PathBuf, get: impl Fn(&str) -> Option<OsString>) -> Self {
        Self {
            home: home::normalize(&home),
            values: KEYS.map(|key| key.spec().env.and_then(&get)),
        }
    }

    pub fn from_process() -> Result<Self, SettingsError> {
        let home = home::from_process()
            .ok_or_else(|| SettingsError::invalid("Cannot find the home directory".into()))?;
        Ok(Self::from_os(home, |name| env::var_os(name)))
    }

    pub fn path(&self) -> PathBuf {
        self.home.join(FILE_NAME)
    }

    pub fn is_set(&self, key: Key) -> bool {
        self.raw(key).is_some()
    }

    fn raw(&self, key: Key) -> Option<&OsStr> {
        self.values[key as usize]
            .as_deref()
            .filter(|value| value.to_str().is_none_or(|text| !text.trim().is_empty()))
    }
}

#[derive(Default)]
pub struct Flags {
    pub endpoint: Option<String>,
    pub ws_endpoint: Option<String>,
    pub lcd_endpoint: Option<String>,
}

impl Flags {
    fn value(&self, key: Key) -> Option<&str> {
        match key {
            Key::KeeperEndpoint => self.endpoint.as_deref(),
            Key::KeeperWsEndpoint => self.ws_endpoint.as_deref(),
            Key::LcdEndpoint => self.lcd_endpoint.as_deref(),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub struct Settings {
    entries: [(Value, Source); KEYS.len()],
    paper_errors: Vec<(Key, SettingsError)>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug)]
pub struct PaperSettings {
    pub capital_usd: f64,
    pub relay_delay_blocks: u64,
    pub engine_idle_minutes: u64,
}

impl Settings {
    pub fn load(flags: &Flags, env: &Environment) -> Result<Self, SettingsError> {
        let file = FileSettings::read(&env.path(), env.raw(Key::UpdateAuto).is_some())?;
        Self::resolve(flags, env, file)
    }

    /// Inspect the file even when flags or environment settings override it.
    pub fn for_doctor(
        flags: &Flags,
        env: &Environment,
    ) -> Result<(Result<Self, SettingsError>, Vec<&'static str>), SettingsError> {
        let invalid_update_override = matches!(
            pick(Key::UpdateAuto, flags, env, None),
            (Err(_), Source::Env)
        );
        let file = FileSettings::read_for_diagnostics(&env.path(), invalid_update_override)?;
        let invalid = KEYS
            .into_iter()
            .filter(|key| {
                file.entries[*key as usize]
                    .as_ref()
                    .is_some_and(Result::is_err)
            })
            .map(|key| key.spec().name)
            .collect();
        let resolved = (|| {
            for key in KEYS {
                let selection = flags
                    .value(key)
                    .map(|value| (key.spec().flag.unwrap_or(key.spec().name), value))
                    .or_else(|| {
                        env.raw(key)
                            .and_then(|value| value.to_str())
                            .zip(key.spec().env)
                            .map(|(value, name)| (name, value))
                    });
                if let Some((source, value)) = selection {
                    key.check_diagnostic_url(value)
                        .map_err(|error| error.with_context(source))?;
                }
            }
            Self::resolve(flags, env, file)
        })();
        Ok((resolved, invalid))
    }

    fn resolve(
        flags: &Flags,
        env: &Environment,
        file: FileSettings,
    ) -> Result<Self, SettingsError> {
        let mut resolved = Self {
            entries: KEYS.map(|key| (key.default_value(), Source::Default)),
            paper_errors: Vec::new(),
            warnings: file.warnings,
        };
        for key in KEYS {
            let index = key as usize;
            let (value, source) = pick(key, flags, env, file.entries[index].as_ref());
            resolved.entries[index] = match value {
                Ok(value) => (value, source),
                Err(error) if key.is_paper() => {
                    resolved.paper_errors.push((key, error));
                    (key.default_value(), Source::Invalid)
                }
                Err(error) if key.is_log() => {
                    let already_off = resolved.value(Key::LogsEnabled).as_bool() == Some(false);
                    let source = if already_off { source } else { Source::Invalid };
                    if source == Source::Invalid
                        && let Some(raw) = env.raw(key)
                    {
                        let detail = if raw.to_str().is_none() {
                            format!("invalid value for {}", key.spec().name)
                        } else {
                            error.to_string()
                        };
                        resolved.warnings.push(format!(
                            "{}: {detail}; logging is off until it is fixed",
                            key.spec().env.expect("environment override")
                        ));
                    }
                    (key.default_value(), source)
                }
                Err(mut error) => {
                    let origin = if source == Source::Flag {
                        key.spec().flag.unwrap_or(key.spec().name)
                    } else {
                        key.spec().env.unwrap_or(key.spec().name)
                    };
                    error.invalid_override = matches!(source, Source::Flag | Source::Env);
                    return Err(error.with_context(origin));
                }
            };
        }
        let http = Key::KeeperEndpoint;
        let ws = Key::KeeperWsEndpoint;
        if resolved.value(ws).is_null() || resolved.source(ws) > resolved.source(http) {
            let endpoint = Endpoint::split(resolved.endpoint()).expect("validated Keeper URL");
            resolved.entries[ws as usize] = (json!(endpoint.websocket()), Source::Derived);
        }
        if [Key::LogsEnabled, Key::LogsKeepDays]
            .into_iter()
            .any(|key| resolved.source(key) == Source::Invalid)
        {
            resolved.entries[Key::LogsEnabled as usize].0 = Value::Bool(false);
        }
        Ok(resolved)
    }

    pub fn value(&self, key: Key) -> &Value {
        &self.entries[key as usize].0
    }

    pub fn source(&self, key: Key) -> Source {
        self.entries[key as usize].1
    }

    /// Report a deferred validation error when a command reads this setting.
    pub fn validate(&self, key: Key) -> Result<(), SettingsError> {
        match self
            .paper_errors
            .iter()
            .find(|(invalid, _)| *invalid == key)
        {
            Some((_, error)) => Err(error.clone()),
            None => Ok(()),
        }
    }

    /// Check the paper settings before using their resolved values.
    pub fn validate_paper(&self) -> Result<(), SettingsError> {
        match self.paper_errors.first() {
            Some((_, error)) => Err(error.clone()),
            None => Ok(()),
        }
    }

    pub fn endpoint(&self) -> &str {
        self.url(Key::KeeperEndpoint)
    }

    pub fn ws_endpoint(&self) -> &str {
        self.url(Key::KeeperWsEndpoint)
    }

    pub fn lcd_endpoint(&self) -> &str {
        self.url(Key::LcdEndpoint)
    }

    /// Whether the person wants every live trade checked against a preview.
    pub fn require_preview(&self) -> bool {
        self.value(Key::TradeRequirePreview) == &Value::Bool(true)
    }

    pub fn paper(&self) -> PaperSettings {
        PaperSettings {
            capital_usd: self
                .value(Key::PaperCapitalUsd)
                .as_f64()
                .expect("resolved capital"),
            relay_delay_blocks: self
                .value(Key::PaperRelayDelayBlocks)
                .as_u64()
                .expect("resolved delay"),
            engine_idle_minutes: self
                .value(Key::PaperEngineIdleMinutes)
                .as_u64()
                .expect("resolved timeout"),
        }
    }

    fn url(&self, key: Key) -> &str {
        self.value(key).as_str().expect("resolved URL")
    }
}

/// Effective logging settings, including the default when config cannot load.
pub fn doctor_log_settings(env: &Environment) -> (bool, Value) {
    let flags = Flags::default();
    let selected = FileSettings::read_for_diagnostics(&env.path(), false)
        .ok()
        .and_then(|file| {
            let value = |key: Key| {
                pick(key, &flags, env, file.entries[key as usize].as_ref())
                    .0
                    .ok()
            };
            (value(Key::LogsEnabled)?.as_bool() == Some(true))
                .then(|| value(Key::LogsKeepDays))
                .flatten()
        });
    selected.map_or_else(
        || (false, Key::LogsKeepDays.default_value()),
        |keep| (true, keep),
    )
}

type Entry = Result<Value, SettingsError>;

#[derive(Default)]
struct FileSettings {
    entries: [Option<Entry>; KEYS.len()],
    warnings: Vec<String>,
}

impl FileSettings {
    fn read_for_diagnostics(path: &Path, update_overridden: bool) -> Result<Self, SettingsError> {
        let file = Self::read(path, update_overridden)?;
        for key in KEYS {
            if let Some(Ok(value)) = &file.entries[key as usize]
                && let Some(url) = value.as_str()
            {
                key.check_diagnostic_url(url)
                    .map_err(|error| error.with_context(&path.display().to_string()))?;
            }
        }
        Ok(file)
    }

    fn read(path: &Path, update_overridden: bool) -> Result<Self, SettingsError> {
        let Some(text) = read_text(path)? else {
            return Ok(Self::default());
        };
        let parsed = ParsedDocument::parse(&text)
            .map_err(|error| parse_error(path, &text, &error, false))?;
        let mut file = Self::default();
        let path = path.display();
        for (section, item) in parsed.document.iter() {
            if let Some(table) = item.as_table_like() {
                for (name, item) in table.iter() {
                    let name = format!("{section}.{name}");
                    let Some(key) = find_key(&name) else {
                        file.warnings
                            .push(format!("{path}: ignoring unknown setting {}", repr(&name)));
                        continue;
                    };
                    if key == Key::UpdateAuto && update_overridden {
                        continue;
                    }
                    let entry = key.read_value(item, &parsed);
                    if let Err(ref error) = entry {
                        if !key.is_log() && !key.is_paper() {
                            return Err(error.clone().with_context(&path.to_string()));
                        }
                        if key.is_log() {
                            file.warnings
                                .push(format!("{path}: {error}; logging is off until it is fixed"));
                        }
                    }
                    file.entries[key as usize] = Some(if key.is_paper() {
                        entry.map_err(|error| error.with_context(&path.to_string()))
                    } else {
                        entry
                    });
                }
            } else if section == "logs" {
                let message = table_error(section);
                for key in [Key::LogsEnabled, Key::LogsKeepDays] {
                    file.entries[key as usize] = Some(Err(SettingsError::invalid(message.clone())));
                }
                file.warnings.push(format!(
                    "{path}: {message}; logging is off until it is fixed"
                ));
            } else if section == "paper" {
                let error = SettingsError::invalid(format!("{path}: {}", table_error(section)));
                for key in KEYS.into_iter().filter(|key| key.is_paper()) {
                    file.entries[key as usize] = Some(Err(error.clone()));
                }
            } else if section == "update" && update_overridden {
                continue;
            } else if KEYS.iter().any(|key| key.section_and_name().0 == section) {
                return Err(SettingsError::invalid(format!(
                    "{path}: {}",
                    table_error(section)
                )));
            } else {
                file.warnings.push(format!(
                    "{path}: ignoring unknown setting {}",
                    repr(section)
                ));
            }
        }
        Ok(file)
    }
}

fn table_error(section: &str) -> String {
    format!("{} must be a table, such as [{section}]", repr(section))
}

fn pick(key: Key, flags: &Flags, env: &Environment, file: Option<&Entry>) -> (Entry, Source) {
    if let Some(raw) = flags.value(key) {
        (key.parse_value(raw), Source::Flag)
    } else if let Some(raw) = env.raw(key) {
        let value = raw.to_str().map_or_else(
            || Err(key.invalid_env_value()),
            |raw| {
                key.parse_value(raw).map_err(|error| {
                    if error.invalid_endpoint {
                        error
                    } else {
                        key.invalid_env_value()
                    }
                })
            },
        );
        (value, Source::Env)
    } else if let Some(value) = file {
        (value.clone(), Source::File)
    } else {
        (Ok(key.default_value()), Source::Default)
    }
}

/// The writer uses file and environment settings independently of CLI flags.
pub(crate) fn log_keep_days(env: &Environment) -> Option<u64> {
    Some(log_keep_value(env)?.as_u64().unwrap_or(u64::MAX))
}

pub(crate) fn log_keep_value(env: &Environment) -> Option<Value> {
    let file = FileSettings::read(&env.path(), false).ok()?;
    let flags = Flags::default();
    let value = |key: Key| {
        pick(key, &flags, env, file.entries[key as usize].as_ref())
            .0
            .ok()
    };
    if value(Key::LogsEnabled)?.as_bool()? {
        value(Key::LogsKeepDays)
    } else {
        None
    }
}

pub(crate) fn log_disabled_in_env(env: &Environment) -> bool {
    env.raw(Key::LogsEnabled)
        .is_some_and(|raw| raw.to_str().and_then(parse_bool) != Some(true))
}

fn read_text(path: &Path) -> Result<Option<String>, SettingsError> {
    Ok(read_raw_text(path)?.map(|text| {
        if text.contains('\r') {
            text.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            text
        }
    }))
}

fn read_raw_text(path: &Path) -> Result<Option<String>, SettingsError> {
    let mut text = String::new();
    match open_regular(path).and_then(|mut file| file.read_to_string(&mut text)) {
        Ok(_) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(SettingsError::invalid(format!(
            "Cannot read {}: {}",
            path.display(),
            os_message(&error)
        ))),
    }
}

fn os_message(error: &io::Error) -> String {
    let message = error.to_string();
    message
        .split_once(" (os error ")
        .map_or(message.clone(), |(text, _)| text.to_owned())
}

// Report positions without quoting input lines, which can contain credentials.
fn parse_error(path: &Path, input: &str, error: &TomlError, editing: bool) -> SettingsError {
    let span = error.span().unwrap_or(input.len()..input.len());
    let message = error.message();
    let duplicate = message == "duplicate key";
    let mut offset = span.start;
    if duplicate
        && !editing
        && let Some(line) = input.get(offset..).and_then(|rest| rest.lines().next())
        && let Ok(document) = ParsedDocument::parse(line)
        && let Some(end) = document
            .document
            .iter()
            .next()
            .and_then(|(_, item)| item.span())
    {
        offset += end.end;
    }
    let before = input.get(..offset).unwrap_or(input);
    let line = before.bytes().filter(|&c| c == b'\n').count() + 1;
    let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
    let character = input.get(offset..).and_then(|tail| tail.chars().next());
    let string_error = message.starts_with("invalid basic string")
        || message.starts_with("invalid literal string");
    let location = if offset >= input.len() {
        "at end of document".into()
    } else {
        format!("at line {line}, column {column}")
    };
    let detail = if editing {
        if character.is_none() {
            format!("Unexpected end of file at line {line} col 0")
        } else if duplicate && let Some(key) = input.get(span) {
            format!(
                "Key {} already exists.",
                json!(key.trim_matches(['"', '\'']))
            )
        } else if string_error && let Some(c) = character.filter(|c| c.is_ascii_control()) {
            format!(
                "Control characters (codes less than 0x1f and 0x7f) are not allowed in strings, use \\u{:04x} instead at line {line} col {}",
                u32::from(c),
                column - 1
            )
        } else {
            format!(
                "Unexpected character: {} at line {line} col {}",
                repr(&character.unwrap_or('\n').to_string()),
                column - 1
            )
        }
    } else {
        let description = if string_error && character.is_none() {
            "Unterminated string".into()
        } else if string_error && let Some(c) = character.filter(|c| c.is_ascii_control()) {
            format!("Illegal character {}", repr(&c.to_string()))
        } else if message.starts_with("unclosed table") {
            "Expected ']' at the end of a table declaration".into()
        } else if message.starts_with("unclosed array table") {
            "Expected ']]' at the end of an array declaration".into()
        } else if duplicate {
            "Cannot overwrite a value".into()
        } else if message.contains("expected `=`") {
            "Expected '=' after a key in a key/value pair".into()
        } else {
            "Invalid value".into()
        };
        format!("{description} ({location})")
    };
    let mut error = SettingsError::invalid(format!("Cannot parse {}: {detail}", path.display()));
    error.malformed_toml = true;
    error
}

pub use edit::{edit_setting, set, unset};
