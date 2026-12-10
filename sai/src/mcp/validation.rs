//! Report tool validation categories and schema-defined fields without rejected input.

use std::fmt::Write as _;

use rmcp::model::Tool;
use sai_core::{keeper::is_market_symbol, settings::repr};
use serde_json::{Map, Value};

pub(super) fn arguments<'a>(
    tool: &'a Tool,
    args: &Map<String, Value>,
) -> Result<Vec<(String, Value)>, Rejected<'a>> {
    let properties = tool.input_schema["properties"]
        .as_object()
        .expect("tool properties");
    let required = tool.input_schema.get("required").and_then(Value::as_array);
    let mut issues = Vec::new();
    let mut converted = Vec::new();
    for (name, schema) in properties {
        let Some(value) = args.get(name) else {
            if required.is_some_and(|fields| fields.iter().any(|field| field == name)) {
                issues.push(Issue::new(Some(name), "Field required", "missing"));
            }
            continue;
        };
        // FastMCP interprets JSON containers and null for fields other than
        // plain strings. Keep the original value available for log metadata.
        let literal_reason = name == "reason" && tool.name.starts_with("paper_trade_");
        let parsed = value
            .as_str()
            .filter(|_| schema["type"] != "string" && !literal_reason)
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .filter(|value| matches!(value, Value::Null | Value::Array(_) | Value::Object(_)));
        let value = parsed.as_ref().unwrap_or(value);
        let live_trade = super::trade::Action::named(&tool.name).is_some();
        if name == "market_id" && (live_trade || tool.name == "paper_trade_open") {
            match market(value) {
                Ok(replacement) => {
                    converted.extend(replacement.or(parsed).map(|value| (name.clone(), value)))
                }
                Err((message, code)) => issues.push(Issue::new(Some(name), message, code)),
            }
            continue;
        }
        if name == "trade_id" && tool.name.starts_with("paper_trade_") {
            if !value.is_string() && !is_integer(value) {
                issues.push(Issue::new(
                    Some(name),
                    "Expected a paper position or order ID",
                    "value_error",
                ));
            }
            continue;
        }
        let schema = if let Some(alternatives) = schema.get("anyOf").and_then(Value::as_array) {
            if value.is_null() {
                converted.extend(parsed.map(|value| (name.clone(), value)));
                continue;
            }
            &alternatives[0]
        } else {
            schema
        };
        if let Some(choices) = schema.get("enum").and_then(Value::as_array) {
            if !choices.contains(value) {
                let choices: Vec<_> = choices
                    .iter()
                    .map(|choice| choice.as_str().map_or_else(|| choice.to_string(), repr))
                    .collect();
                let (last, rest) = choices.split_last().expect("enum has choices");
                let message = format!("Input should be {} or {last}", rest.join(", "));
                issues.push(Issue::new(Some(name), message, "literal_error"));
            }
            continue;
        }
        let conversion = match schema["type"].as_str() {
            Some("string") if !value.is_string() => {
                Err(("Input should be a valid string", "string_type"))
            }
            Some("integer")
                if matches!(name.as_str(), "trade_id" | "percent")
                    && (live_trade || tool.name == "paper_trade_partial_close") =>
            {
                trade_integer(value, TRADE_INTEGER)
            }
            Some("integer") => integer(value),
            Some("number") => number(value),
            Some("boolean") => boolean(value),
            _ => Ok(None),
        };
        match conversion {
            Ok(replacement) => {
                converted.extend(replacement.or(parsed).map(|value| (name.clone(), value)))
            }
            Err((message, code)) => issues.push(Issue::new(Some(name), message, code)),
        }
    }
    for name in args.keys() {
        if !properties.contains_key(name) {
            issues.push(Issue::new(
                None,
                "Extra inputs are not permitted",
                "extra_forbidden",
            ));
        }
    }
    if issues.is_empty() {
        Ok(converted)
    } else {
        Err(Rejected(issues))
    }
}

pub(super) struct Rejected<'a>(Vec<Issue<'a>>);

impl Rejected<'_> {
    pub(super) fn field(&self, name: &str) -> bool {
        self.0.iter().any(|issue| issue.field == Some(name))
    }

    pub(super) fn message(self, tool: &Tool) -> String {
        if tool.name == "auth_use" {
            return "Argument 'addr' must be a string.".into();
        }
        if tool.name == "logs_intent" {
            return match self.0[0].field {
                Some("key") => "Argument 'key' must be a string.",
                Some("offline") => "Argument 'offline' must be a boolean.",
                Some("addr") => "Argument 'addr' must be a string or null.",
                Some("before") => "Argument 'before' must be a string or null.",
                _ => "Expected audit arguments 'key' (a string), 'offline' (a boolean), 'addr' (a string or null), 'before' (a string or null).",
            }.into();
        }
        let count = self.0.len();
        let plural = if count == 1 { "" } else { "s" };
        let mut message = format!(
            "Error executing tool {}: {count} validation error{plural} for {}Arguments",
            tool.name, tool.name,
        );
        for Issue {
            field,
            message: detail,
            code,
        } in self.0
        {
            if let Some(field) = field {
                let _ = write!(message, "\n{field}");
            }
            let _ = write!(message, "\n  {detail} [type={code}]");
        }
        message
    }
}

struct Issue<'a> {
    field: Option<&'a str>,
    message: String,
    code: &'static str,
}

impl<'a> Issue<'a> {
    fn new(field: Option<&'a str>, message: impl Into<String>, code: &'static str) -> Self {
        Self {
            field,
            message: message.into(),
            code,
        }
    }
}

fn is_integer(value: &Value) -> bool {
    value
        .as_number()
        .is_some_and(|number| !number.as_str().contains(['.', 'e', 'E']))
}

type Conversion = Result<Option<Value>, (&'static str, &'static str)>;

const TRADE_INTEGER: &str =
    "Value error, Expected a nonnegative integer or a string of ASCII digits";

/// Accept a market ID like trade IDs do, or keep a symbol for the Keeper lookup.
fn market(value: &Value) -> Conversion {
    match value {
        Value::String(text) if is_market_symbol(text) => Ok(None),
        _ => trade_integer(
            value,
            "Value error, Expected a market ID (a nonnegative integer or a string of ASCII digits) or a market symbol",
        ),
    }
}

fn trade_integer(value: &Value, expected: &'static str) -> Conversion {
    match value {
        Value::Number(number) if number.as_str() == "-0" => Ok(Some(Value::from(0))),
        Value::Number(number) if is_integer(value) && !number.as_str().starts_with('-') => Ok(None),
        Value::String(text)
            if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            integer(value)
        }
        _ => Err((expected, "value_error")),
    }
}

fn integer(value: &Value) -> Conversion {
    match value {
        Value::Bool(flag) => Ok(Some(Value::from(u8::from(*flag)))),
        Value::Number(_) if is_integer(value) => Ok(None),
        Value::Number(number) => {
            let float = number
                .as_f64()
                .filter(|value| value.is_finite())
                .ok_or(("Input should be a finite number", "finite_number"))?;
            if float.fract() != 0.0 {
                return Err((
                    "Input should be a valid integer, got a number with a fractional part",
                    "int_from_float",
                ));
            }
            if float.abs() >= 2_f64.powi(63) {
                return Err((
                    "Unable to parse input string as an integer, exceeded maximum size",
                    "int_parsing_size",
                ));
            }
            let value = if float == 0.0 {
                Value::from(0)
            } else {
                serde_json::from_str(&format!("{float:.0}")).expect("finite integral float")
            };
            Ok(Some(value))
        }
        Value::String(text)
            if text.bytes().filter(u8::is_ascii_digit).take(4301).count() > 4300 =>
        {
            Err((
                "Unable to parse input string as an integer, exceeded maximum size",
                "int_parsing_size",
            ))
        }
        Value::String(text) => integer_string(text).map(Some).ok_or((
            "Input should be a valid integer, unable to parse string as an integer",
            "int_parsing",
        )),
        _ => Err(("Input should be a valid integer", "int_type")),
    }
}

fn integer_string(text: &str) -> Option<Value> {
    let text = text.trim();
    let (whole, fraction) = text.split_once('.').unwrap_or((text, "0"));
    if fraction.is_empty() || !fraction.bytes().all(|byte| byte == b'0') {
        return None;
    }
    let digits = whole.strip_prefix(['+', '-']).unwrap_or(whole);
    if !digits
        .split('_')
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    let digits = digits.trim_start_matches(['0', '_']).replace('_', "");
    if digits.is_empty() {
        return Some(Value::from(0));
    }
    let sign = if whole.starts_with('-') { "-" } else { "" };
    serde_json::from_str(&format!("{sign}{digits}")).ok()
}

fn number(value: &Value) -> Conversion {
    if float_value(value).is_some() {
        return Ok(None);
    }
    if value.is_string() {
        return Err((
            "Input should be a valid number, unable to parse string as a number",
            "float_parsing",
        ));
    }
    Err(("Input should be a valid number", "float_type"))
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

fn boolean(value: &Value) -> Conversion {
    const TYPE: (&str, &str) = ("Input should be a valid boolean", "bool_type");
    const PARSING: (&str, &str) = (
        "Input should be a valid boolean, unable to interpret input",
        "bool_parsing",
    );
    let flag = match value {
        Value::Bool(_) => return Ok(None),
        Value::Number(number) => {
            let integral = if is_integer(value) {
                number.as_i64()
            } else {
                number
                    .as_f64()
                    .filter(|n| n.fract() == 0.0 && n.abs() < 2_f64.powi(63))
                    .map(|n| n as i64)
            };
            match integral {
                Some(0) => false,
                Some(1) => true,
                Some(_) => return Err(PARSING),
                None => return Err(TYPE),
            }
        }
        Value::String(text) => match text.to_ascii_lowercase().as_str() {
            "1" | "on" | "t" | "true" | "y" | "yes" => true,
            "0" | "off" | "f" | "false" | "n" | "no" => false,
            _ => return Err(PARSING),
        },
        _ => return Err(TYPE),
    };
    Ok(Some(Value::Bool(flag)))
}
