use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use sai_core::paper::{
    events::{Event, EventKind, Order, OrderType, Origin, RunSource, Side},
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
        Self::start_command(sai(home))
    }

    fn start_command(mut command: Command) -> Self {
        let mut child = command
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

#[cfg(target_os = "linux")]
#[test]
fn paper_stdio_never_refreshes_or_writes_sessions() {
    use std::{mem::MaybeUninit, time::Instant};

    use rustix::{fs::inotify, io::Errno};
    use sai_core::storage::{Session, Storage};
    use zeroize::Zeroizing;

    let home = tempdir().unwrap();
    let mut command = sai(home.path());
    command.env("SAI_LOG", "1");
    let mut mcp = StdioMcp::start_command(command);
    let logs = home.path().join("logs");
    let wait_for_log = |event: &str, tool: Option<&str>| {
        let start = Instant::now();
        loop {
            let found = fs::read_dir(&logs)
                .into_iter()
                .flatten()
                .flatten()
                .any(|entry| {
                    entry.file_name().to_string_lossy().starts_with("mcp-")
                        && fs::read_to_string(entry.path()).is_ok_and(|text| {
                            text.lines().any(|line| {
                                serde_json::from_str::<Value>(line).is_ok_and(|row| {
                                    row["event"] == event
                                        && tool.is_none_or(|name| row["tool"] == name)
                                })
                            })
                        })
                });
            if found {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "{event} for {tool:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    };
    // Seed after the startup events have drained. Those events belong to the live server.
    wait_for_log("mcp.server_start", None);
    let addr = "0x1111111111111111111111111111111111111111";
    Storage::new(home.path())
        .save_session(Session::new(
            Zeroizing::new("synthetic-paper-mcp-session-test".into()),
            addr.into(),
            "2099-01-01T00:00:00Z".into(),
            "https://keeper.invalid/graphql".into(),
        ))
        .unwrap();
    let sessions = home.path().join("trader/sessions.json");
    let before = fs::read(&sessions).unwrap();
    let notify = inotify::init(inotify::CreateFlags::NONBLOCK).unwrap();
    inotify::add_watch(&notify, &sessions, inotify::WatchFlags::ALL_EVENTS).unwrap();
    let mut buffer = [MaybeUninit::uninit(); 512];
    let mut watched = inotify::Reader::new(notify, &mut buffer);

    let invalid = mcp.call("paper_run", json!({"action": "fund", "addr": "local"}));
    assert_eq!(invalid["isError"], true);
    wait_for_log("mcp.tool_result", Some("paper_run"));
    assert_eq!(watched.next().unwrap_err(), Errno::AGAIN);

    let value = mcp.value("paper_read", json!({"view": "balances"}));
    assert_eq!(value["account"], addr);
    wait_for_log("mcp.tool_result", Some("paper_read"));
    let mut opens = 0;
    loop {
        match watched.next() {
            Ok(event) => {
                let flags = event.events();
                assert!(
                    inotify::ReadFlags::OPEN
                        .union(inotify::ReadFlags::ACCESS)
                        .union(inotify::ReadFlags::CLOSE_NOWRITE)
                        .contains(flags),
                    "{flags:?}"
                );
                opens += usize::from(flags.contains(inotify::ReadFlags::OPEN));
            }
            Err(Errno::AGAIN) => break,
            Err(error) => panic!("{error}"),
        }
    }
    assert_eq!(opens, 1, "only account selection reads the session store");
    assert!(fs::read(sessions).unwrap() == before);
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
        "paper_run",
        json!({"action": "init", "addr": "local", "capital_usd": 250, "relay_delay_blocks": 2}),
    );
    let run_id = &started["runId"];
    assert!(run_id.is_string(), "{started}");
    let info = mcp.value("mcp_info", json!({}));
    assert_eq!(&info["paper"]["runId"], run_id);
    assert_eq!(info["paper"]["account"], "local");
    assert_eq!(
        mcp.paper(
            "paper_run",
            json!({"action": "fund", "amount": "50"}),
            run_id
        )["balanceUsd"],
        300.0
    );
    assert_eq!(
        mcp.paper(
            "paper_run",
            json!({"action": "withdraw", "amount": 25}),
            run_id
        )["balanceUsd"],
        275.0
    );

    for (name, args) in [
        ("paper_read", json!({"view": "overview", "addr": "local"})),
        ("paper_read", json!({"view": "positions"})),
        ("paper_read", json!({"view": "history"})),
        ("paper_read", json!({"view": "orders", "all": true})),
        (
            "paper_read",
            json!({"view": "fills", "since": "2020-01-01T00:00:00Z", "market": "BTC"}),
        ),
        ("paper_read", json!({"view": "pnl", "by": "market"})),
        (
            "paper_read",
            json!({"view": "stats", "since": "2020-01-01"}),
        ),
        ("paper_read", json!({"view": "intents"})),
    ] {
        assert!(
            mcp.paper(name, args.clone(), run_id).get("error").is_none(),
            "{name} {args}"
        );
    }
    assert_eq!(
        mcp.paper("paper_read", json!({"view": "verify"}), run_id)["ok"],
        true
    );
    let balance = sai(home.path())
        .args(["paper", "--json", "account", "balances"])
        .output()
        .unwrap();
    assert!(balance.status.success());
    let balance: Value = serde_json::from_slice(&balance.stdout).unwrap();
    assert_eq!(
        mcp.paper("paper_read", json!({"view": "balances"}), run_id),
        balance
    );

    let reset = mcp.value(
        "paper_run",
        json!({"action": "reset", "capital_usd": "500"}),
    );
    assert_ne!(&reset["runId"], run_id);
    assert_eq!(
        mcp.paper("paper_read", json!({"view": "runs"}), &reset["runId"])["runs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let journal = mcp.paper(
        "paper_read",
        json!({"view": "journal", "run": run_id}),
        run_id,
    );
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
    assert_eq!(paper.len(), 4);
    for tool in paper {
        let fields = &tool["inputSchema"]["properties"];
        assert!(fields.get("addr").is_some());
        assert!(fields.get("preview_digest").is_none());
        assert!(fields.get("allow_concurrent_open").is_none());
        let required = tool["outputSchema"]["required"].as_array().unwrap();
        assert_eq!(required.len(), 3);
        for field in ["mode", "account", "runId"] {
            assert!(required.iter().any(|name| name == field));
        }
    }

    let open = json!({
        "action": "open", "market_id": "BTC", "side": "long", "order_type": "market",
        "amount": "100", "leverage": "2", "slippage": "1", "reason": "test"
    });
    let mut invalid = open.clone();
    invalid["preview_digest"] = json!("unused");
    assert_eq!(mcp.call("paper_trade", invalid)["isError"], true);
    let invalid = json!({"action": "cancel", "trade_id": {"id": "order"}});
    assert_eq!(mcp.call("paper_trade", invalid)["isError"], true);
    for reason in [r#"{"signal":"breakout"}"#, "null"] {
        let mut open = open.clone();
        open["reason"] = json!(reason);
        let value = mcp.paper("paper_trade", open, &Value::Null);
        assert!(
            value["error"]
                .as_str()
                .unwrap()
                .contains("No active paper run")
        );
    }
    for (name, args) in [
        ("paper_trade", open),
        (
            "paper_trade",
            json!({"action": "close", "trade_id": "position"}),
        ),
        (
            "paper_trade",
            json!({"action": "close", "trade_id": "position", "percent": "50"}),
        ),
        (
            "paper_trade",
            json!({"action": "cancel", "trade_id": "order", "reason": "cancel test"}),
        ),
        (
            "paper_trade",
            json!({"action": "tpsl", "trade_id": "position", "clear_stop_loss": true}),
        ),
        (
            "paper_trade",
            json!({"action": "leverage", "trade_id": "position", "leverage": "3"}),
        ),
        (
            "paper_trade",
            json!({"action": "margin", "trade_id": "position", "direction": "add", "amount": "10"}),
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

    let started = mcp.value("paper_run", json!({"action": "init"}));
    let run_id = started["runId"].as_str().unwrap();
    let unknown = mcp.paper(
        "paper_intent_wait",
        json!({"key": "missing", "timeout": 0.001}),
        &started["runId"],
    );
    let cli = sai(home.path())
        .args([
            "paper",
            "--json",
            "intent",
            "wait",
            "missing",
            "--timeout",
            "0.001",
        ])
        .output()
        .unwrap();
    let cli: Value = serde_json::from_slice(&cli.stdout).unwrap();
    assert_eq!(unknown["code"], "OUTCOME_UNKNOWN");
    assert!(unknown["error"]["retryable"].is_boolean());
    assert_eq!(unknown, cli);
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
    for (name, args, outcome) in [
        (
            "paper_read",
            json!({"view": "intents", "key": "recorded-order"}),
            "terminal-filled",
        ),
        (
            "paper_intent_wait",
            json!({"key": "recorded-order"}),
            "filled",
        ),
    ] {
        let value = mcp.paper(name, args, &started["runId"]);
        assert_eq!(value["outcome"], outcome);
    }
}

/// Record fills around one UTC day. Each fee is a distinct power of two, so a
/// fee total shows which fills it includes.
fn record_boundary_fills(home: &Path) {
    let event = |ts: &str, kind| {
        let mut event = Event::new("local", "window-run", Origin::Cli, kind);
        event.ts = ts.into();
        event
    };
    let mut events = vec![event(
        "2026-12-08T12:00:00Z",
        EventKind::RunStarted {
            capital_usd: 10_000.0,
            relay_delay_blocks: 2,
            source: RunSource::Init,
        },
    )];
    for (index, (ts, fee_usd)) in [
        ("2026-12-09T23:59:59.999Z", 1.0),
        ("2026-12-10T00:00:00Z", 2.0),
        ("2026-12-10T23:59:59.999Z", 4.0),
        ("2026-12-11T00:00:00Z", 8.0),
    ]
    .into_iter()
    .enumerate()
    {
        let order_id = format!("order-{index}");
        events.push(event(
            ts,
            EventKind::OrderPlaced(Order {
                order_id: order_id.clone(),
                market: "BTC".into(),
                market_id: Some(0),
                side: Side::Long,
                order_type: OrderType::Market,
                collateral_usd: 100.0,
                leverage: 2.0,
                trigger_price: None,
                slippage_pct: 1.0,
                tp: None,
                requested_tp: None,
                sl: None,
                reference_price: 48_000.0,
                placed_block: 100,
                reason: None,
            }),
        ));
        events.push(event(
            ts,
            EventKind::OrderFilled {
                order_id,
                position_id: format!("position-{index}"),
                price: 48_000.0,
                block: 102,
                fee_usd,
                fill_slippage_usd: 0.0,
            },
        ));
    }
    append(&PaperPaths::new(home), &events).unwrap();
}

#[test]
fn one_window_selects_the_same_fills_in_every_paper_view() {
    let home = tempdir().unwrap();
    record_boundary_fills(home.path());
    let mut mcp = StdioMcp::start(home.path());
    let run_id = json!("window-run");
    let sum = |value: &Value| -> f64 {
        let fills = value["fills"].as_array().unwrap();
        fills
            .iter()
            .map(|fill| fill["feeUsd"].as_f64().unwrap())
            .sum()
    };
    for (since, until, fees, count) in [
        (None, None, 15.0, 4),
        (Some("2026-12-10"), Some("2026-12-10"), 6.0, 2),
        (Some("2026-12-10"), None, 14.0, 3),
        (None, Some("2026-12-10"), 7.0, 3),
        // Exact timestamps include the events on both boundaries.
        (
            Some("2026-12-10T00:00:00Z"),
            Some("2026-12-10T23:59:59.999Z"),
            6.0,
            2,
        ),
        (
            Some("2026-12-10T01:00:00+01:00"),
            Some("2026-12-10"),
            6.0,
            2,
        ),
        (
            Some("2026-12-10T00:00:00.001Z"),
            Some("2026-12-10T23:59:59.999Z"),
            4.0,
            1,
        ),
        (
            Some("2026-12-10T00:00:00Z"),
            Some("2026-12-10T23:59:59.998Z"),
            2.0,
            1,
        ),
        // `paper fills --since` accepted this spelling before it took dates.
        (Some("2026-12-10 00:00:00 +0000"), None, 14.0, 3),
    ] {
        let window = format!("{since:?} to {until:?}");
        let mut read = |view: &str| {
            let args = json!({"view": view, "since": since, "until": until});
            mcp.paper("paper_read", args, &run_id)
        };
        let fills = read("fills");
        assert_eq!(sum(&fills), fees, "{window}");
        assert_eq!(fills["fills"].as_array().unwrap().len(), count, "{window}");
        assert_eq!(read("pnl")["feesUsd"], fees, "{window}");
        let stats = read("stats");
        assert_eq!(stats["feesUsd"], fees, "{window}");
        assert_eq!(stats["fills"], count, "{window}");
        assert_eq!(read("verify")["ok"], true, "{window}");

        let mut cli = sai(home.path());
        cli.args(["paper", "--json", "fills"]);
        for (flag, value) in [("--since", since), ("--until", until)] {
            if let Some(value) = value {
                cli.args([flag, value]);
            }
        }
        let output = cli.output().unwrap();
        assert!(output.status.success(), "{window}");
        let cli: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(cli, fills, "{window}");
    }
}

#[test]
fn window_errors_name_flags_only_in_the_cli() {
    let home = tempdir().unwrap();
    for command in ["fills", "pnl", "stats", "verify"] {
        for (args, expected) in [
            (
                ["--since", "later", "--until", "2026-12-10"],
                "--since must be an RFC 3339 timestamp or a UTC date",
            ),
            (
                ["--since", "2026-12-11", "--until", "2026-12-10"],
                "--since must be at or before --until.",
            ),
        ] {
            let output = sai(home.path())
                .args(["paper", "--json", command])
                .args(args)
                .output()
                .unwrap();
            // A bad window is an invalid request (1), not a usage error (2).
            assert_eq!(output.status.code(), Some(1), "{command}");
            let text = String::from_utf8_lossy(&output.stdout).into_owned()
                + &String::from_utf8_lossy(&output.stderr);
            assert!(text.contains(expected), "{command}: {text}");
        }
    }
}

/// Answer each request with the recorded markets and prices.
fn keeper() -> String {
    let recorded: Value = serde_json::from_str(include_str!(
        "../src/paper/trade/fixtures/btc-keeper-snapshot.json"
    ))
    .unwrap();
    let mut data = recorded["markets"].clone();
    data["oracle"] = recorded["prices"]["oracle"].clone();
    let body = json!({"data": data}).to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            reader.read_exact(&mut vec![0; length]).unwrap();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    endpoint
}

#[test]
fn paper_errors_name_tools_in_mcp_and_commands_in_the_cli() {
    let home = tempdir().unwrap();
    let mut command = sai(home.path());
    command.env("SAI_ENDPOINT", keeper());
    let mut mcp = StdioMcp::start_command(command);
    let open = |market: &str| {
        json!({
            "action": "open", "market_id": market, "side": "long", "order_type": "market",
            "amount": "100", "leverage": "2", "slippage": "1"
        })
    };
    let mut check = |name: &str, args: Value, run_id: &Value, expected: &str| {
        let value = mcp.paper(name, args.clone(), run_id);
        assert_eq!(value["error"], expected, "{name} {args}");
    };
    for (name, args, expected) in [
        (
            "paper_read",
            json!({"view": "pnl"}),
            "No current paper run. Start one with paper_run action=init.",
        ),
        (
            "paper_run",
            json!({"action": "fund", "amount": "1"}),
            "No active paper run. Use paper_run action=init first.",
        ),
        (
            "paper_trade",
            open("BTC"),
            "No active paper run. Call paper_run action=init or check whether the run was reset.",
        ),
    ] {
        check(name, args, &Value::Null, expected);
    }
    for (args, expected) in [
        (["pnl", "--by", "day"], "Start one with `sai paper init`."),
        (["init", "--capital-usd", "100"], ""),
        (
            ["init", "--capital-usd", "100"],
            "Use `sai paper reset` to start another.",
        ),
    ] {
        let output = sai(home.path())
            .args(["paper", "--json"])
            .args(args)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        assert!(text.contains(expected), "{args:?}: {text}");
    }
    let recorded = read(&PaperPaths::new(home.path())).unwrap();
    let run_id = json!(recorded[0].run_id);
    for (name, args, expected) in [
        (
            "paper_run",
            json!({"action": "init"}),
            "An active paper run already exists. Use paper_run action=reset to start another.",
        ),
        (
            "paper_trade",
            open("NOPE"),
            "Unknown market symbol. Call market_read view=markets.",
        ),
        (
            "paper_trade",
            open("999"),
            "Unknown USDC market. Call market_read view=markets.",
        ),
    ] {
        check(name, args, &run_id, expected);
    }
}

#[test]
fn paper_run_reads_numbers_and_strings_as_the_same_amount() {
    let home = tempdir().unwrap();
    let mut mcp = StdioMcp::start(home.path());
    for amount in [json!("100"), json!(100)] {
        let started = mcp.value(
            "paper_run",
            json!({"action": "reset", "capital_usd": amount}),
        );
        assert_eq!(started["capitalUsd"], 100.0);
        for (action, balance) in [("fund", 200.0), ("withdraw", 100.0)] {
            let args = json!({"action": action, "amount": amount});
            let value = mcp.paper("paper_run", args, &started["runId"]);
            assert_eq!(value["amountUsd"], 100.0);
            assert_eq!(value["balanceUsd"], balance);
        }
    }
}

#[test]
fn paper_argument_errors_stop_before_the_journal_and_keeper() {
    let home = tempdir().unwrap();
    let journal = home.path().join("paper/journal.jsonl");
    fs::create_dir_all(journal.parent().unwrap()).unwrap();
    // Reading this journal fails, so a call that got that far would say so.
    fs::write(&journal, "unreadable\n").unwrap();
    let keeper = TcpListener::bind("127.0.0.1:0").unwrap();
    keeper.set_nonblocking(true).unwrap();
    let mut command = sai(home.path());
    command.env(
        "SAI_ENDPOINT",
        format!("http://{}", keeper.local_addr().unwrap()),
    );
    let mut mcp = StdioMcp::start_command(command);

    let mut cases = vec![
        (
            "paper_read",
            json!({"view": "journal", "run": "marked", "all_runs": true}),
            "paper_read view=journal takes run or all_runs, not both.",
        ),
        (
            "paper_intent_wait",
            json!({"key": "marked", "timeout": -1}),
            "Timeout must be a positive finite number of seconds",
        ),
    ];
    for view in ["fills", "pnl", "stats", "verify"] {
        cases.extend([
            (
                "paper_read",
                json!({"view": view, "since": "marked"}),
                "since must be an RFC 3339 timestamp or a UTC date",
            ),
            (
                "paper_read",
                json!({"view": view, "since": "2026-12-11", "until": "2026-12-10"}),
                "since must be at or before until.",
            ),
        ]);
    }
    for (name, args, expected) in cases {
        let result = mcp.call(name, args.clone());
        assert_eq!(result["isError"], true, "{name} {args}: {result}");
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with(expected), "{name} {args}: {text}");
        assert!(!text.contains("marked"), "{text}");
    }
    let read = mcp.value("paper_read", json!({"view": "journal"}));
    assert!(
        read["error"].as_str().unwrap().starts_with("Paper journal"),
        "{read}"
    );
    assert_eq!(fs::read_to_string(&journal).unwrap(), "unreadable\n");
    let error = keeper.accept().unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
}

#[test]
fn paper_address_errors_name_addr_in_mcp_and_the_flag_in_the_cli() {
    let home = tempdir().unwrap();
    let mut mcp = StdioMcp::start(home.path());
    for (addr, tool_text, cli_text) in [
        (
            "bad",
            "Expected an EVM address or local for addr.",
            "Expected an EVM address or local for --as.",
        ),
        (
            "0x1111111111111111111111111111111111111111",
            "The addr is not a connected Sai account.",
            "The address passed to --as is not a connected Sai account.",
        ),
    ] {
        let value = mcp.value("paper_read", json!({"view": "runs", "addr": addr}));
        assert_eq!(value["error"], tool_text);
        let output = sai(home.path())
            .args(["--as", addr, "paper", "--json", "runs"])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        assert!(text.contains(cli_text), "{text}");
    }
}
