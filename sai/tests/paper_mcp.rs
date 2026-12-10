use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use sai_core::paper::{
    events::{Event, EventKind, Order, OrderType, Origin, Side},
    journal::{PaperPaths, append, read},
};
use serde_json::{Value, json};
use tempfile::tempdir;

fn sai(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sai"));
    command
        .env("SAI_HOME", home)
        .env("SAI_UPDATE_AUTO", "false")
        .env("SAI_LOG", "0");
    command
}

struct StdioMcp {
    child: Child,
    input: ChildStdin,
    output: mpsc::Receiver<Value>,
    id: u32,
}

impl StdioMcp {
    fn start(home: &Path) -> Self {
        let mut child = sai(home)
            .args(["mcp", "serve"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let stdout: ChildStdout = child.stdout.take().unwrap();
        let (sender, output) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let frame = serde_json::from_str(&line.unwrap()).unwrap();
                if sender.send(frame).is_err() {
                    break;
                }
            }
        });
        let mut mcp = Self {
            child,
            input,
            output,
            id: 0,
        };
        let init = mcp.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": {"name": "paper-test", "version": "1"}
            }),
        );
        let instructions = init["result"]["instructions"].as_str().unwrap();
        assert!(instructions.contains("Paper trades need no sign-in or preview"));
        mcp.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        mcp
    }

    fn send(&mut self, frame: Value) {
        writeln!(self.input, "{frame}").unwrap();
        self.input.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params}));
        let frame = self.output.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(frame["id"], self.id);
        frame
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))["result"].clone()
    }

    fn value(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.call(name, arguments);
        let text =
            serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(result["structuredContent"], text);
        text
    }

    fn paper(&mut self, name: &str, arguments: Value, run_id: &Value) -> Value {
        let value = self.value(name, arguments);
        assert_eq!(value["mode"], "paper", "{name}: {value}");
        assert_eq!(value["account"], "local", "{name}: {value}");
        assert_eq!(&value["runId"], run_id, "{name}: {value}");
        value
    }
}

impl Drop for StdioMcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn paper_stdio_lifecycle_and_cli_share_the_journal() {
    let home = tempdir().unwrap();
    let mut mcp = StdioMcp::start(home.path());
    let before = mcp.value("mcp_info", json!({}));
    assert_eq!(before["trading"]["available"], false);
    assert_eq!(before["paper"]["available"], true);
    assert_eq!(before["paper"]["engine"]["running"], false);
    assert_eq!(before["paper"]["runId"], Value::Null);
    assert!(!PaperPaths::new(home.path()).root.exists());

    let started = mcp.value(
        "paper_init",
        json!({"addr": "local", "capital_usd": 250, "relay_delay_blocks": 2}),
    );
    let run_id = &started["runId"];
    assert!(run_id.is_string(), "{started}");
    let info = mcp.value("mcp_info", json!({}));
    assert_eq!(&info["paper"]["runId"], run_id);
    assert_eq!(info["paper"]["account"], "local");
    assert_eq!(
        mcp.paper("paper_fund", json!({"amount": "50"}), run_id)["balanceUsd"],
        300.0
    );
    assert_eq!(
        mcp.paper("paper_withdraw", json!({"amount": 25}), run_id)["balanceUsd"],
        275.0
    );

    for (name, args) in [
        ("paper_account_overview", json!({"addr": "local"})),
        ("paper_account_positions", json!({})),
        ("paper_account_history", json!({})),
        ("paper_orders", json!({"all": true})),
        (
            "paper_fills",
            json!({"since": "2020-01-01T00:00:00Z", "market": "BTC"}),
        ),
        ("paper_pnl", json!({"by": "market"})),
        ("paper_stats", json!({"since": "2020-01-01"})),
        ("paper_intent_status", json!({})),
    ] {
        assert!(
            mcp.paper(name, args, run_id).get("error").is_none(),
            "{name}"
        );
    }
    assert_eq!(mcp.paper("paper_verify", json!({}), run_id)["ok"], true);
    let balance = sai(home.path())
        .args(["paper", "--json", "account", "balances"])
        .output()
        .unwrap();
    assert!(balance.status.success());
    let balance: Value = serde_json::from_slice(&balance.stdout).unwrap();
    assert_eq!(
        mcp.paper("paper_account_balances", json!({}), run_id),
        balance
    );

    let reset = mcp.value("paper_reset", json!({"capital_usd": 500}));
    assert_ne!(&reset["runId"], run_id);
    assert_eq!(
        mcp.paper("paper_runs", json!({}), &reset["runId"])["runs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let journal = mcp.paper("paper_journal", json!({"run": run_id}), run_id);
    let recorded = read(&PaperPaths::new(home.path())).unwrap();
    assert!(recorded.iter().all(|event| event.origin == Origin::Mcp));
    let events = journal["events"].as_array().unwrap();
    assert!(events.iter().any(|event| event["kind"] == "funded"));
    assert!(events.iter().any(|event| event["kind"] == "run_ended"));
}

#[test]
fn paper_stdio_trade_tools_validate_and_intents_read_recorded_fills() {
    let home = tempdir().unwrap();
    let mut mcp = StdioMcp::start(home.path());
    let listed = mcp.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    let paper: Vec<_> = tools
        .iter()
        .filter(|tool| tool["name"].as_str().unwrap().starts_with("paper_"))
        .collect();
    assert_eq!(paper.len(), 24);
    for tool in paper {
        let fields = &tool["inputSchema"]["properties"];
        assert!(fields.get("addr").is_some());
        assert!(fields.get("preview_digest").is_none());
        assert!(fields.get("allow_concurrent_open").is_none());
        assert_eq!(
            tool["outputSchema"]["required"],
            json!(["mode", "account", "runId"])
        );
    }

    let open = json!({
        "market_id": "BTC", "side": "long", "order_type": "market",
        "amount": "100", "leverage": "2", "slippage": "1", "reason": "test"
    });
    let mut invalid = open.clone();
    invalid["preview_digest"] = json!("unused");
    assert_eq!(mcp.call("paper_trade_open", invalid)["isError"], true);
    let invalid = json!({"trade_id": {"id": "order"}});
    assert_eq!(mcp.call("paper_trade_cancel", invalid)["isError"], true);
    for (name, args) in [
        ("paper_trade_open", open),
        ("paper_trade_close", json!({"trade_id": "position"})),
        (
            "paper_trade_partial_close",
            json!({"trade_id": "position", "percent": "50"}),
        ),
        (
            "paper_trade_cancel",
            json!({"trade_id": "order", "reason": "cancel test"}),
        ),
        (
            "paper_trade_tpsl",
            json!({"trade_id": "position", "clear_stop_loss": true}),
        ),
        (
            "paper_trade_leverage",
            json!({"trade_id": "position", "leverage": "3"}),
        ),
        (
            "paper_trade_margin",
            json!({"trade_id": "position", "direction": "add", "amount": "10"}),
        ),
    ] {
        let value = mcp.paper(name, args, &Value::Null);
        assert!(
            value["error"]
                .as_str()
                .unwrap()
                .contains("No active paper run"),
            "{name}: {value}"
        );
    }

    let started = mcp.value("paper_init", json!({}));
    let run_id = started["runId"].as_str().unwrap();
    let recorded: Value = serde_json::from_str(include_str!(
        "../src/paper/trade/fixtures/btc-fill-write.json"
    ))
    .unwrap();
    let price = recorded["priceUsd"].as_f64().unwrap();
    let block = recorded["lastUpdatedBlock"]["block"].as_u64().unwrap();
    append(
        &PaperPaths::new(home.path()),
        &[
            Event::new(
                "local",
                run_id,
                Origin::Mcp,
                EventKind::OrderPlaced(Order {
                    order_id: "recorded-order".into(),
                    market: "BTC".into(),
                    market_id: None,
                    side: Side::Long,
                    order_type: OrderType::Market,
                    collateral_usd: 100.0,
                    leverage: 2.0,
                    trigger_price: None,
                    slippage_pct: 1.0,
                    tp: None,
                    requested_tp: None,
                    sl: None,
                    reference_price: price,
                    placed_block: block - 3,
                    reason: Some("fixture".into()),
                }),
            ),
            Event::new(
                "local",
                run_id,
                Origin::Engine,
                EventKind::OrderFilled {
                    order_id: "recorded-order".into(),
                    position_id: "recorded-position".into(),
                    price,
                    block,
                    fee_usd: 0.1,
                    fill_slippage_usd: 0.0,
                },
            ),
        ],
    )
    .unwrap();
    for (name, outcome) in [
        ("paper_intent_status", "terminal-filled"),
        ("paper_intent_wait", "filled"),
    ] {
        let value = mcp.paper(name, json!({"key": "recorded-order"}), &started["runId"]);
        assert_eq!(value["outcome"], outcome);
    }
}
