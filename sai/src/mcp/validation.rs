//! Check a call against the action table. Report every problem at once, and
//! never repeat the caller's values or unknown argument names.

use rmcp::model::Tool;
use sai_core::keeper::is_market_symbol;
use serde_json::{Map, Value};

use super::routes::{self, Route};

const TPSL: [&str; 4] = [
    "take_profit",
    "stop_loss",
    "clear_take_profit",
    "clear_stop_loss",
];

/// Money, prices, and ratios, sent as decimal strings.
pub(super) const DECIMALS: [&str; 8] = [
    "amount",
    "leverage",
    "slippage",
    "price",
    "take_profit",
    "stop_loss",
    "reference_price",
    "capital_usd",
];

/// Return the arguments that the caller gave, converted to the types the
/// action uses. `null`, and `false` for a boolean, count as not given.
pub(super) fn arguments(
    tool: &'static Tool,
    route: Option<&Route>,
    args: &Map<String, Value>,
) -> Result<Map<String, Value>, Rejected> {
    let properties = routes::properties(tool);
    let selector = routes::selector(tool);
    let mut given = Map::new();
    let mut invalid = Vec::new();
    let mut refused = Vec::new();
    for (name, schema) in properties {
        let Some(value) = args.get(name).filter(|_| Some(name.as_str()) != selector) else {
            continue;
        };
        let converted = convert(name, schema, value, tool.name.starts_with("paper_"));
        if matches!(converted, Ok(None)) {
            continue;
        }
        if route.is_some_and(|route| !route.takes().any(|taken| taken == name)) {
            refused.push(name.as_str());
            continue;
        }
        match converted {
            Ok(value) => given.extend(value.map(|value| (name.clone(), value))),
            Err(expected) => invalid.push((name.as_str(), expected)),
        }
    }
    let unknown = args
        .iter()
        .filter(|(name, value)| {
            // Old callers can still send arguments that no longer do anything.
            // `cancel_order=true` never gets here, because it names a retired
            // use of the tool.
            let retired = match (tool.name.as_ref(), name.as_str()) {
                ("trade_close", "cancel_order") => boolean(value) == Some(false),
                ("trade_open", "allow_concurrent_open") => boolean(value).is_some(),
                _ => false,
            };
            !(properties.contains_key(*name) || value.is_null() || retired)
        })
        .count();

    let mut problems = Vec::new();
    let label = route.map_or_else(|| tool.name.to_string(), Route::label);
    if let Some(route) = route {
        let has = |name: &str| {
            given.contains_key(name) || invalid.iter().any(|(field, _)| *field == name)
        };
        let mut missing: Vec<_> = route
            .required
            .iter()
            .copied()
            .filter(|name| !has(name))
            .collect();
        let triggered = matches!(
            given.get("order_type").and_then(Value::as_str),
            Some("limit" | "stop")
        );
        if triggered && !has("price") {
            missing.push("price");
        }
        if !missing.is_empty() {
            problems.push(format!("{label} is missing: {}.", missing.join(", ")));
        }
        if !refused.is_empty() {
            problems.push(format!("{label} does not take: {}.", refused.join(", ")));
        }
        if unknown > 0 {
            problems.push(unknown_arguments(&label, unknown));
        }
        if !problems.is_empty() {
            let takes: Vec<_> = route.takes().collect();
            problems.push(match (takes.is_empty(), selector) {
                (false, _) => format!("It takes {}.", takes.join(", ")),
                (true, Some(_)) => "It takes no other arguments.".into(),
                (true, None) => "It takes no arguments.".into(),
            });
        }
        if route.operation.ends_with("_tpsl") && !TPSL.iter().any(|name| has(name)) {
            problems.push(format!(
                "{label} needs at least one of: {}.",
                TPSL.join(", ")
            ));
        }
    } else {
        let selector = selector.expect("a tool without actions always has a route");
        problems.push(format!(
            "{label} needs {selector} to be {}.",
            one_of(&properties[selector]["enum"])
        ));
        if unknown > 0 {
            problems.push(unknown_arguments(&label, unknown));
        }
    }
    problems.extend(
        invalid
            .iter()
            .map(|(name, expected)| format!("{name} must be {expected}.")),
    );
    if problems.is_empty() {
        return Ok(given);
    }
    // Without a route, the value that should have picked one is wrong.
    let choice = selector.filter(|_| route.is_none());
    let fields = invalid.into_iter().map(|(name, _)| name);
    Err(Rejected {
        fields: fields
            .chain(refused)
            .chain(choice)
            .map(str::to_owned)
            .collect(),
        message: problems.join(" ") + routes::nothing_done(&tool.name),
    })
}

pub(super) struct Rejected {
    fields: Vec<String>,
    pub message: String,
}

impl Rejected {
    pub(super) fn field(&self, name: &str) -> bool {
        self.fields.iter().any(|field| field == name)
    }
}

fn unknown_arguments(label: &str, count: usize) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{label} got {count} unknown argument{plural}.")
}

fn one_of(choices: &Value) -> String {
    let choices: Vec<_> = choices
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    format!("one of: {}", choices.join(", "))
}

/// Convert one argument, or return `None` for a value that means "not given".
/// The error completes the sentence "NAME must be ...".
fn convert(
    name: &str,
    schema: &Value,
    value: &Value,
    paper: bool,
) -> Result<Option<Value>, String> {
    // Some clients send the text "null" for an optional argument. Refuse it for
    // a percent, price, amount, or preview digest: dropping one could close a
    // whole position, open one without its stop-loss, or skip the check against
    // a preview. A journal reason can be any text.
    let literal =
        matches!(name, "reason" | "percent" | "preview_digest") || DECIMALS.contains(&name);
    if value.is_null() || (value == "null" && !literal) {
        return Ok(None);
    }
    let kind = schema["type"]
        .as_str()
        .or_else(|| schema["anyOf"][0]["type"].as_str());
    let (converted, expected) = match name {
        // A symbol stays a string for the Keeper lookup.
        "market_id" => (
            whole(value).or_else(|| {
                value
                    .as_str()
                    .is_some_and(is_market_symbol)
                    .then(|| value.clone())
            }),
            "a market ID (a nonnegative integer or a string of ASCII digits) or a market symbol",
        ),
        "trade_id" if paper => (
            (value.is_string() || is_integer(value)).then(|| value.clone()),
            "a paper position or order ID",
        ),
        "trade_id" | "relay_delay_blocks" => (
            whole(value),
            "a nonnegative integer or a string of ASCII digits",
        ),
        "percent" => (
            whole(value).filter(|value| value.as_u64().is_some_and(|n| (1..=99).contains(&n))),
            "an integer from 1 to 99",
        ),
        _ if DECIMALS.contains(&name) => {
            (decimal(value, paper), "a decimal string, such as \"100\"")
        }
        _ if schema["enum"].is_array() => {
            let choices = &schema["enum"];
            return if choices.as_array().is_some_and(|all| all.contains(value)) {
                Ok(Some(value.clone()))
            } else {
                Err(one_of(choices))
            };
        }
        _ => match kind {
            Some("boolean") => match boolean(value) {
                Some(false) => return Ok(None),
                flag => (flag.map(Value::Bool), "true or false"),
            },
            Some("number") => (float_value(value).map(|_| value.clone()), "a number"),
            _ => (value.is_string().then(|| value.clone()), "a string"),
        },
    };
    converted.map(Some).ok_or_else(|| expected.to_owned())
}

fn is_integer(value: &Value) -> bool {
    value
        .as_number()
        .is_some_and(|number| !number.as_str().contains(['.', 'e', 'E']))
}

/// Read a nonnegative integer from a JSON integer or a string of digits.
fn whole(value: &Value) -> Option<Value> {
    let digits = match value {
        Value::Number(number) if number.as_str() == "-0" => "0",
        Value::Number(number) => number.as_str(),
        Value::String(text) => text,
        _ => return None,
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let significant = digits.trim_start_matches('0');
    serde_json::from_str(if significant.is_empty() {
        "0"
    } else {
        significant
    })
    .ok()
}

/// Read a decimal string. Paper also takes a JSON number and keeps its written
/// digits. A live trade must submit exactly the text that the user confirmed.
fn decimal(value: &Value, paper: bool) -> Option<Value> {
    let text = match value {
        Value::String(text) => text.as_str(),
        Value::Number(number) if paper => number.as_str(),
        _ => return None,
    };
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
    [whole, fraction]
        .iter()
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| Value::from(text))
}

pub(super) fn float_value(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Value::Number(number) if is_integer(value) => number.as_f64(),
        Value::Number(number) => number.as_str().parse().ok(),
        Value::String(text) => {
            let text = text.trim();
            if text.starts_with('_') || text.ends_with('_') || text.contains("__") {
                return None;
            }
            text.replace('_', "").parse().ok()
        }
        _ => None,
    }
}

pub(super) fn boolean(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::Number(number) => match number.as_f64()? {
            0.0 => Some(false),
            1.0 => Some(true),
            _ => None,
        },
        Value::String(text) => match text.to_ascii_lowercase().as_str() {
            "1" | "on" | "t" | "true" | "y" | "yes" => Some(true),
            "0" | "off" | "f" | "false" | "n" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    }
}
