//! The action table. It converts each public call into the internal operation
//! that runs it, and names the replacement for each retired tool.

use std::sync::LazyLock;

use rmcp::model::Tool;
use serde_json::{Map, Value, json};

use super::{TOOLS, validation};

pub(super) const TOOL_RENAMED: &str = "TOOL_RENAMED";

/// One action or view of a tool, and exactly the arguments that it takes.
pub(super) struct Route {
    pub tool: &'static str,
    /// The `action` or `view` value. Empty for a tool that has neither.
    choice: &'static str,
    /// The 0.4.1 tool name, which the code behind the boundary still uses.
    /// `preview_cancel` and `trade_cancel` are the only additions.
    pub operation: &'static str,
    pub required: &'static [&'static str],
    optional: &'static [&'static str],
}

const fn route(
    tool: &'static str,
    choice: &'static str,
    operation: &'static str,
    required: &'static [&'static str],
    optional: &'static [&'static str],
) -> Route {
    Route {
        tool,
        choice,
        operation,
        required,
        optional,
    }
}

const ADDR: &[&str] = &["addr"];

#[rustfmt::skip]
static ROUTES: &[Route] = &[
    route("mcp_info", "", "mcp_info", &[], &[]),
    route("auth_list", "", "auth_list", &[], &[]),
    route("auth_use", "", "auth_use", ADDR, &[]),
    route("market_read", "markets", "market_list", &[], &[]),
    route("market_read", "prices", "market_prices", &[], &[]),
    route("account_read", "overview", "account_overview", &[], ADDR),
    route("account_read", "positions", "account_positions", &[], ADDR),
    route("account_read", "balances", "account_balances", &[], ADDR),
    route("account_read", "history", "account_history", &[], ADDR),
    route("intent_status", "status", "intent_status", &[], &["key", "addr"]),
    route("intent_status", "local", "intent_local", &[], ADDR),
    route("intent_status", "log", "logs_intent", &["key"], &["addr", "offline", "before"]),
    route("intent_wait", "", "intent_wait", &["key"], &["addr", "timeout"]),
    route("preview", "open", "preview_open",
        &["market_id", "side", "order_type", "amount", "leverage", "slippage"],
        &["price", "take_profit", "stop_loss", "addr"]),
    route("preview", "close", "preview_close", &["trade_id"], &["percent", "addr"]),
    route("preview", "cancel", "preview_cancel", &["trade_id"], ADDR),
    route("preview", "tpsl", "preview_tpsl", &["trade_id"],
        &["take_profit", "stop_loss", "clear_take_profit", "clear_stop_loss", "addr"]),
    route("preview", "leverage", "preview_leverage", &["trade_id", "leverage"], ADDR),
    route("preview", "margin", "preview_margin", &["trade_id", "direction", "amount"], ADDR),
    route("trade_open", "", "trade_open",
        &["market_id", "side", "order_type", "amount", "leverage", "slippage"],
        &["price", "take_profit", "stop_loss", "preview_digest", "reference_price", "allow_concurrent_open", "addr"]),
    route("trade_close", "", "trade_close", &["trade_id"], &["percent", "preview_digest", "addr"]),
    route("trade_cancel", "", "trade_cancel", &["trade_id"], &["preview_digest", "addr"]),
    route("trade_adjust", "tpsl", "trade_tpsl", &["trade_id"],
        &["take_profit", "stop_loss", "clear_take_profit", "clear_stop_loss", "preview_digest",
            "addr"]),
    route("trade_adjust", "leverage", "trade_leverage",
        &["trade_id", "leverage"], &["preview_digest", "addr"]),
    route("trade_adjust", "margin", "trade_margin",
        &["trade_id", "direction", "amount"], &["preview_digest", "addr"]),
    route("paper_trade", "open", "paper_trade_open",
        &["market_id", "side", "order_type", "amount", "leverage", "slippage"],
        &["price", "take_profit", "stop_loss", "reason", "addr"]),
    route("paper_trade", "close", "paper_trade_close", &["trade_id"],
        &["percent", "reason", "addr"]),
    route("paper_trade", "cancel", "paper_trade_cancel", &["trade_id"], &["reason", "addr"]),
    route("paper_trade", "tpsl", "paper_trade_tpsl", &["trade_id"],
        &["take_profit", "stop_loss", "clear_take_profit", "clear_stop_loss", "reason", "addr"]),
    route("paper_trade", "leverage", "paper_trade_leverage", &["trade_id", "leverage"],
        &["reason", "addr"]),
    route("paper_trade", "margin", "paper_trade_margin", &["trade_id", "direction", "amount"],
        &["reason", "addr"]),
    route("paper_read", "overview", "paper_account_overview", &[], ADDR),
    route("paper_read", "positions", "paper_account_positions", &[], ADDR),
    route("paper_read", "orders", "paper_orders", &[], &["all", "addr"]),
    route("paper_read", "fills", "paper_fills", &[], &["since", "until", "market", "addr"]),
    route("paper_read", "history", "paper_account_history", &[], ADDR),
    route("paper_read", "balances", "paper_account_balances", &[], ADDR),
    route("paper_read", "intents", "paper_intent_status", &[], &["key", "addr"]),
    route("paper_read", "pnl", "paper_pnl", &[], &["since", "until", "by", "addr"]),
    route("paper_read", "stats", "paper_stats", &[], &["since", "until", "addr"]),
    route("paper_read", "runs", "paper_runs", &[], ADDR),
    route("paper_read", "journal", "paper_journal", &[], &["run", "all_runs", "addr"]),
    route("paper_read", "verify", "paper_verify", &[], &["since", "until", "addr"]),
    route("paper_run", "init", "paper_init", &[], &["capital_usd", "relay_delay_blocks", "addr"]),
    route("paper_run", "reset", "paper_reset", &[], &["capital_usd", "relay_delay_blocks", "addr"]),
    route("paper_run", "fund", "paper_fund", &["amount"], ADDR),
    route("paper_run", "withdraw", "paper_withdraw", &["amount"], ADDR),
    route("paper_intent_wait", "", "paper_intent_wait", &["key"], &["addr", "timeout"]),
];

/// Retired tools that shared an operation with another tool.
const MERGED: [(&str, &str); 4] = [
    ("auth_status", "auth_list"),
    ("preview_partial_close", "preview_close"),
    ("trade_partial_close", "trade_close"),
    ("paper_trade_partial_close", "paper_trade_close"),
];

impl Route {
    pub(super) fn takes(&self) -> impl Iterator<Item = &'static str> {
        self.required.iter().chain(self.optional).copied()
    }

    /// Name the call as the caller wrote it, such as `trade_adjust action=margin`.
    pub(super) fn label(&self) -> String {
        match self.selection() {
            Some(selection) => format!("{} {selection}", self.tool),
            None => self.tool.to_owned(),
        }
    }

    fn selector(&self) -> Option<&'static str> {
        let tool = TOOLS.iter().find(|tool| tool.name == self.tool)?;
        selector(tool)
    }

    fn selection(&self) -> Option<String> {
        self.selector()
            .map(|selector| format!("{selector}={}", self.choice))
    }

    /// Finish checked arguments and return the 0.4.1 operation to run.
    pub(super) fn internal(&self, args: &mut Map<String, Value>) -> &'static str {
        let partial = args.contains_key("percent");
        match self.operation {
            "preview_close" if partial => "preview_partial_close",
            "trade_close" if partial => "trade_partial_close",
            "paper_trade_close" if partial => "paper_trade_partial_close",
            "preview_cancel" | "trade_cancel" => {
                args.insert("cancel_order".into(), json!(true));
                if self.operation == "preview_cancel" {
                    "preview_close"
                } else {
                    "trade_close"
                }
            }
            operation => operation,
        }
    }
}

pub(super) fn properties(tool: &'static Tool) -> &'static Map<String, Value> {
    tool.input_schema["properties"]
        .as_object()
        .expect("tool properties")
}

/// The argument that picks the action, if the tool has more than one.
pub(super) fn selector(tool: &'static Tool) -> Option<&'static str> {
    ["action", "view"]
        .into_iter()
        .find(|name| properties(tool).contains_key(*name))
}

/// Find the action that a call names, or the tool's default view.
pub(super) fn select(tool: &'static Tool, args: &Map<String, Value>) -> Option<&'static Route> {
    let choice = match selector(tool) {
        None => "",
        Some(selector) => match args.get(selector) {
            None | Some(Value::Null) => properties(tool)[selector]["default"].as_str()?,
            Some(choice) => choice.as_str()?,
        },
    };
    ROUTES
        .iter()
        .find(|route| route.tool == tool.name && route.choice == choice)
}

/// Say that a refused write did nothing. Reads and previews never do anything.
pub(super) fn nothing_done(tool: &str) -> &'static str {
    match tool {
        "paper_trade" | "paper_run" => " Nothing was recorded.",
        _ if tool.starts_with("trade_") => " Nothing was submitted.",
        _ => "",
    }
}

/// Whether `name` is an operation that the server writes to its logs.
pub(super) fn is_operation(name: &str) -> bool {
    ROUTES.iter().any(|route| route.operation == name)
}

fn by_operation(operation: &str) -> &'static Route {
    ROUTES
        .iter()
        .find(|route| route.operation == operation)
        .expect("a route for each operation")
}

fn retired() -> impl Iterator<Item = (&'static str, &'static Route)> {
    ROUTES
        .iter()
        .map(|route| (route.operation, route))
        .chain(MERGED.map(|(name, operation)| (name, by_operation(operation))))
        .filter(|(name, _)| {
            // `preview_cancel` was never a public tool.
            *name != "preview_cancel" && !ROUTES.iter().any(|route| route.tool == *name)
        })
}

/// An argument that a 0.4.1 tool took and its replacement does not.
fn dropped(name: &str) -> Option<&'static str> {
    match name {
        "auth_status" => Some("addr"),
        "preview_close" | "trade_close" | "paper_trade_close" => Some("cancel_order"),
        "paper_trade_open" => Some("reference_price"),
        _ => None,
    }
}

/// Answer a call to a name or argument that 0.5.0 retired.
pub(super) fn renamed(name: &str, args: &Map<String, Value>) -> Option<Value> {
    let cancels = args
        .get("cancel_order")
        .is_some_and(|value| validation::boolean(value) == Some(true));
    if name == "trade_close" {
        return cancels.then(|| {
            json!({
                "code": TOOL_RENAMED,
                "error": "trade_close no longer cancels orders. Nothing was submitted. Call trade_cancel with the same trade_id and addr, and any preview_digest.",
                "replacement": {"tool": "trade_cancel", "arguments": {}},
            })
        });
    }
    let (_, mut route) = retired().find(|(retired, _)| *retired == name)?;
    match name {
        "preview_close" if cancels => route = by_operation("preview_cancel"),
        "paper_trade_close" if cancels => route = by_operation("paper_trade_cancel"),
        _ => (),
    }
    let same = route.takes().next().is_some();
    let with = match (route.selection(), same) {
        (Some(selection), true) => format!(" with {selection} and the same other arguments"),
        (Some(selection), false) => format!(" with {selection}"),
        (None, true) => " with the same arguments".into(),
        (None, false) => String::new(),
    };
    let leave_out = dropped(name)
        .map(|argument| format!(" Leave out {argument}."))
        .unwrap_or_default();
    let partial = if name.ends_with("_partial_close") {
        " Pass percent, because leaving it out closes the whole position."
    } else {
        ""
    };
    let arguments: Map<_, _> = route
        .selector()
        .map(|selector| (selector.to_owned(), json!(route.choice)))
        .into_iter()
        .collect();
    Some(json!({
        "code": TOOL_RENAMED,
        "error": format!(
            "{name} was replaced in sai 0.5.0.{} Call {}{with}.{partial}{leave_out}",
            nothing_done(route.tool), route.tool,
        ),
        "replacement": {"tool": route.tool, "arguments": arguments},
    }))
}

/// Argument names by tool, for logs. Logs from 0.4.1 name the retired tools.
pub(super) fn logged_arguments(name: &str) -> Option<&'static Map<String, Value>> {
    static ARGUMENTS: LazyLock<Vec<(&str, Map<String, Value>)>> = LazyLock::new(|| {
        let listed = TOOLS
            .iter()
            .map(|tool| (tool.name.as_ref(), properties(tool).clone()));
        let retired = retired().map(|(name, route)| {
            let names = route.takes().map(|name| (name.to_owned(), Value::Null));
            (name, names.collect())
        });
        listed
            .chain(retired)
            .map(|(name, mut arguments): (&str, Map<_, _>)| {
                arguments.extend(dropped(name).map(|name| (name.to_owned(), Value::Null)));
                (name, arguments)
            })
            .collect()
    });
    ARGUMENTS
        .iter()
        .find(|(tool, _)| *tool == name)
        .map(|(_, arguments)| arguments)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::mcp::trade;

    const TOOL_NAMES: [&str; 16] = [
        "mcp_info",
        "auth_list",
        "auth_use",
        "market_read",
        "account_read",
        "intent_status",
        "intent_wait",
        "preview",
        "trade_open",
        "trade_close",
        "trade_cancel",
        "trade_adjust",
        "paper_trade",
        "paper_read",
        "paper_run",
        "paper_intent_wait",
    ];

    fn tool(route: &Route) -> &'static Tool {
        TOOLS.iter().find(|tool| tool.name == route.tool).unwrap()
    }

    /// A value that the server accepts for each argument.
    fn sample(name: &str, tool: &'static Tool) -> Value {
        let schema = &properties(tool)[name];
        match name {
            "market_id" | "trade_id" => json!(7),
            "percent" => json!(50),
            "order_type" => json!("market"),
            _ if validation::DECIMALS.contains(&name) => json!("2.5"),
            _ if schema["enum"].is_array() => schema["enum"][0].clone(),
            _ => match schema["type"].as_str() {
                Some("boolean") => json!(true),
                Some("integer") => json!(3),
                Some("number") => json!(1.5),
                _ => json!("text"),
            },
        }
    }

    fn call(route: &Route, names: impl IntoIterator<Item = &'static str>) -> Map<String, Value> {
        let tool = tool(route);
        let choice = route
            .selector()
            .map(|selector| (selector.to_owned(), json!(route.choice)));
        choice
            .into_iter()
            .chain(
                names
                    .into_iter()
                    .map(|name| (name.to_owned(), sample(name, tool))),
            )
            .collect()
    }

    fn check(route: &Route, args: &Map<String, Value>) -> Result<Map<String, Value>, String> {
        let tool = tool(route);
        let selected = select(tool, args).unwrap();
        assert_eq!(selected.operation, route.operation);
        validation::arguments(tool, Some(selected), args).map_err(|error| error.message)
    }

    #[test]
    fn the_server_lists_exactly_the_designed_tools() {
        let listed: Vec<_> = TOOLS.iter().map(|tool| tool.name.as_ref()).collect();
        assert_eq!(listed, TOOL_NAMES);
        for tool in TOOLS.iter() {
            let hints = tool.annotations.as_ref().expect("annotations");
            assert!(hints.read_only_hint.is_some() && hints.destructive_hint.is_some());
            assert_eq!(tool.input_schema["additionalProperties"], false);
        }
    }

    #[test]
    fn the_table_covers_every_listed_action_and_argument() {
        for tool in TOOLS.iter() {
            let routes: Vec<_> = ROUTES
                .iter()
                .filter(|route| route.tool == tool.name)
                .collect();
            let choices: Vec<_> = routes.iter().map(|route| json!(route.choice)).collect();
            let selector = selector(tool);
            match selector {
                Some(name) => {
                    let listed = properties(tool)[name]["enum"].as_array().unwrap();
                    assert_eq!(choices.len(), listed.len(), "{}", tool.name);
                    assert!(listed.iter().all(|choice| choices.contains(choice)));
                }
                None => assert_eq!(choices, [json!("")], "{}", tool.name),
            }
            let table: BTreeSet<_> = routes.iter().flat_map(|route| route.takes()).collect();
            let listed: BTreeSet<_> = properties(tool)
                .keys()
                .map(String::as_str)
                .filter(|name| Some(*name) != selector)
                .collect();
            assert_eq!(table, listed, "{}", tool.name);
            // The schema can only require what every action requires.
            let required: BTreeSet<_> = tool
                .input_schema
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|name| name.as_str().unwrap())
                .filter(|name| Some(*name) != selector)
                .collect();
            let shared: BTreeSet<_> = routes[0]
                .required
                .iter()
                .copied()
                .filter(|name| routes.iter().all(|route| route.required.contains(name)))
                .collect();
            assert_eq!(required, shared, "{}", tool.name);
        }
    }

    /// Read which actions take an argument, and which require it, from
    /// sentences such as "open and tpsl." or "margin, required: USDC to add."
    fn described<'a>(text: &'a str, choices: &[&str]) -> [BTreeSet<&'a str>; 2] {
        let [mut taken, mut required] = [BTreeSet::new(), BTreeSet::new()];
        for sentence in text.split(". ") {
            let mut words = sentence
                .split([' ', ',', ':', '.'])
                .filter(|word| !word.is_empty() && *word != "and")
                .peekable();
            let mut named = Vec::new();
            while let Some(choice) = words.next_if(|word| choices.contains(word)) {
                named.push(choice);
            }
            match words.next() {
                Some("required") => required.extend(named.iter().copied()),
                None | Some("only" | "optional") => (),
                Some(_) => continue,
            }
            taken.extend(named);
        }
        [taken, required]
    }

    #[test]
    fn argument_descriptions_agree_with_the_table() {
        for tool in TOOLS.iter() {
            let Some(selector) = selector(tool) else {
                continue;
            };
            let routes: Vec<_> = ROUTES
                .iter()
                .filter(|route| route.tool == tool.name)
                .collect();
            let choices: Vec<_> = routes.iter().map(|route| route.choice).collect();
            for (name, schema) in properties(tool) {
                if name == selector {
                    continue;
                }
                let text = schema["description"].as_str().unwrap();
                let [mut taken, mut required] = described(text, &choices);
                if let Some(except) = text.strip_prefix("Required for every action except ") {
                    let except = except.split('.').next().unwrap();
                    taken.extend(choices.iter().filter(|choice| **choice != except));
                    required.clone_from(&taken);
                }
                let in_table = |takes: &dyn Fn(&Route) -> bool| -> BTreeSet<&str> {
                    routes
                        .iter()
                        .filter(|route| takes(route))
                        .map(|route| route.choice)
                        .collect()
                };
                let takes = in_table(&|route| route.takes().any(|taken| taken == name));
                let needs = in_table(&|route| route.required.contains(&name.as_str()));
                if taken.is_empty() {
                    // No action is named, so all of them take it.
                    assert_eq!(takes.len(), choices.len(), "{}.{name}", tool.name);
                } else {
                    assert_eq!(taken, takes, "{}.{name}: {text}", tool.name);
                    assert_eq!(required, needs, "{}.{name}: {text}", tool.name);
                }
            }
        }
    }

    #[test]
    fn every_action_takes_its_arguments_and_reports_all_missing_ones() {
        for route in ROUTES {
            let all = call(route, route.takes());
            assert_eq!(
                check(route, &all).unwrap().len(),
                route.takes().count(),
                "{}",
                route.label()
            );
            if !route.required.is_empty() {
                let error = check(route, &call(route, [])).unwrap_err();
                let missing = format!("is missing: {}.", route.required.join(", "));
                assert!(error.contains(&missing), "{error}");
            }
            for name in route.required {
                let mut args = call(route, route.takes());
                args[*name] = Value::Null;
                let error = check(route, &args).unwrap_err();
                assert!(error.contains(&format!("is missing: {name}.")), "{error}");
            }
        }
    }

    #[test]
    fn every_action_refuses_every_argument_it_does_not_take() {
        for route in ROUTES {
            let tool = tool(route);
            let foreign = properties(tool).keys().map(String::as_str).filter(|name| {
                Some(*name) != route.selector() && !route.takes().any(|taken| taken == *name)
            });
            for name in foreign {
                let mut args = call(route, route.takes());
                args.insert(name.into(), sample(name, tool));
                let error = check(route, &args).unwrap_err();
                assert!(
                    error.starts_with(&format!("{} does not take: {name}.", route.label())),
                    "{error}"
                );
                args.insert(name.into(), Value::Null);
                assert!(check(route, &args).is_ok(), "{name}");
            }
            let mut args = call(route, route.takes());
            args.insert("marked-field".into(), json!("marked-value"));
            let error = check(route, &args).unwrap_err();
            assert!(error.contains("got 1 unknown argument."), "{error}");
            assert!(!error.contains("marked-"), "{error}");
        }
    }

    #[test]
    fn paper_calls_never_name_a_live_operation() {
        for route in ROUTES {
            let paper = route.tool.starts_with("paper_");
            for names in [route.takes().collect::<Vec<_>>(), route.required.to_vec()] {
                let mut args = check(route, &call(route, names)).unwrap_or_default();
                let operation = route.internal(&mut args);
                assert_eq!(operation.starts_with("paper_"), paper, "{operation}");
                let live = trade::Action::named(operation).is_some();
                assert_eq!(
                    live,
                    route.tool == "preview" || route.tool.starts_with("trade_"),
                    "{operation}"
                );
            }
        }
    }

    #[test]
    fn calls_become_the_operations_that_0_4_1_ran() {
        for (tool_name, args, operation, internal) in [
            (
                "preview",
                json!({"action": "cancel", "trade_id": "007"}),
                "preview_close",
                json!({"trade_id": 7, "cancel_order": true}),
            ),
            (
                "trade_cancel",
                json!({"trade_id": 7, "preview_digest": "d"}),
                "trade_close",
                json!({"trade_id": 7, "preview_digest": "d", "cancel_order": true}),
            ),
            (
                "trade_close",
                json!({"trade_id": 7, "preview_digest": "d", "percent": 25}),
                "trade_partial_close",
                json!({"trade_id": 7, "preview_digest": "d", "percent": 25}),
            ),
            (
                "trade_close",
                json!({"trade_id": 7, "preview_digest": "d", "cancel_order": false, "percent": null}),
                "trade_close",
                json!({"trade_id": 7, "preview_digest": "d"}),
            ),
            (
                "paper_trade",
                json!({"action": "close", "trade_id": "p", "percent": 25}),
                "paper_trade_partial_close",
                json!({"trade_id": "p", "percent": 25}),
            ),
            (
                "paper_run",
                json!({"action": "fund", "amount": 100}),
                "paper_fund",
                json!({"amount": "100"}),
            ),
            (
                "paper_trade",
                json!({"action": "leverage", "trade_id": "p", "leverage": 2.50}),
                "paper_trade_leverage",
                json!({"trade_id": "p", "leverage": "2.5"}),
            ),
            ("market_read", json!({}), "market_list", json!({})),
            (
                "intent_status",
                json!({"view": null, "key": "null"}),
                "intent_status",
                json!({}),
            ),
        ] {
            let tool = TOOLS.iter().find(|tool| tool.name == tool_name).unwrap();
            let args = args.as_object().unwrap();
            let route = select(tool, args).unwrap();
            let mut args = validation::arguments(tool, Some(route), args)
                .unwrap_or_else(|error| panic!("{}", error.message));
            assert_eq!(route.internal(&mut args), operation);
            assert_eq!(Value::Object(args), internal);
        }
    }

    #[test]
    fn the_text_null_never_drops_a_percent_or_a_price() {
        let literal = |name: &&str| *name == "percent" || validation::DECIMALS.contains(name);
        for route in ROUTES {
            for name in route.takes().filter(literal) {
                let mut args = call(route, route.takes());
                args[name] = json!("null");
                let error = check(route, &args).unwrap_err();
                assert!(error.starts_with(&format!("{name} must be ")), "{error}");
                if !route.required.contains(&name) {
                    args[name] = Value::Null;
                    assert!(!check(route, &args).unwrap().contains_key(name));
                }
            }
        }
    }

    #[test]
    fn only_paper_tools_take_numbers_for_decimals() {
        for route in ROUTES {
            for name in route
                .takes()
                .filter(|name| validation::DECIMALS.contains(name))
            {
                let mut args = call(route, route.takes());
                args[name] = json!(100);
                let checked = check(route, &args);
                if route.tool.starts_with("paper_") {
                    assert_eq!(checked.unwrap()[name], "100");
                } else {
                    let error = checked.unwrap_err();
                    let expected = format!("{name} must be a decimal string, such as \"100\".");
                    assert!(error.starts_with(&expected), "{error}");
                }
            }
        }
    }

    #[test]
    fn log_arguments_cover_the_tools_that_0_4_1_listed() {
        assert_eq!(retired().count(), 42);
        for (name, argument) in [
            ("auth_status", "addr"),
            ("preview_close", "cancel_order"),
            ("trade_close", "cancel_order"),
            ("trade_close", "percent"),
            ("trade_partial_close", "percent"),
            ("paper_trade_open", "reference_price"),
            ("paper_trade_close", "cancel_order"),
            ("logs_intent", "before"),
            ("paper_fills", "since"),
            ("trade_adjust", "action"),
        ] {
            assert!(
                logged_arguments(name).unwrap().contains_key(argument),
                "{name}.{argument}"
            );
        }
        assert!(logged_arguments("preview_cancel").is_none());
        assert!(logged_arguments("unknown").is_none());
    }
}
