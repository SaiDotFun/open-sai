//! Exercise the installed command protocol with a private profile and a loopback Keeper.
use sai_core::storage::{IntentStatus, Session, Storage};
use serde_json::{Value, json};
use std::{
    process::{Output, Stdio},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    process::{Child, Command},
    time::timeout,
};

#[path = "trade_flow/cli_confirmation.rs"]
mod cli_confirmation;
#[path = "trade_flow/direct.rs"]
mod direct;
#[path = "trade_flow/final_position.rs"]
mod final_position;
#[path = "trade_flow/root_requests.rs"]
mod root_requests;
#[path = "trade_flow/tool_list.rs"]
mod tool_list;

const ADDR: &str = "0x1111111111111111111111111111111111111111";
const OTHER: &str = "0x2222222222222222222222222222222222222222";
const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LIMIT: Duration = Duration::from_secs(4);

struct Profile {
    home: tempfile::TempDir,
    listener: TcpListener,
    endpoint: String,
}

impl Profile {
    async fn new() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let endpoint = format!("http://{}/query", listener.local_addr().unwrap());
        Self {
            listener,
            endpoint,
            home: tempfile::tempdir().unwrap(),
        }
    }
    fn store(&self) -> Storage<'static> {
        Storage::new(self.home.path())
    }
    fn save(&self, addr: &str, token: &str) {
        self.store()
            .save_session(Session::new(
                token.to_owned().into(),
                addr.into(),
                "2099-01-01T00:00:00Z".into(),
                self.endpoint.clone(),
            ))
            .unwrap();
    }
    fn reserve(&self) {
        self.store()
            .pending("K", &self.endpoint, ADDR, "OPEN_TRADE", "")
            .unwrap();
    }
    fn status(&self, key: &str) -> String {
        let (account, status) = self
            .store()
            .intent_record(&self.endpoint, key)
            .unwrap()
            .unwrap();
        assert_eq!(account, ADDR);
        status
    }
    fn start(&self, args: &[&str]) -> Child {
        Command::new(env!("CARGO_BIN_EXE_sai"))
            .env_clear()
            .current_dir(self.home.path())
            .env("HOME", self.home.path())
            .env("SAI_HOME", self.home.path())
            .env("CI", "1")
            .env("SAI_ENDPOINT", &self.endpoint)
            .env("SAI_LCD_ENDPOINT", self.endpoint.trim_end_matches("/query"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }
    fn wait(&self) -> Child {
        self.start(&["--json", "intent", "wait", ADDR, "--key", "K"])
    }
    async fn request(&self) -> Request {
        timeout(LIMIT, async {
            let mut line = String::new();
            let (mut reader, path) = loop {
                let (stream, _) = self.listener.accept().await.unwrap();
                let mut reader = BufReader::new(stream);
                line.clear();
                reader.read_line(&mut line).await.unwrap();
                // Host port probes can arrive before the CLI's request.
                if !line.starts_with("GET / HTTP/") {
                    break (reader, line.split_whitespace().nth(1).unwrap().to_owned());
                }
            };
            let mut len = 0;
            let mut auth = false;
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                let (key, value) = line.split_once(':').unwrap();
                if key.eq_ignore_ascii_case("content-length") {
                    len = value.trim().parse().unwrap();
                }
                auth |= key.eq_ignore_ascii_case("authorization");
            }
            let mut bytes = vec![0; len];
            reader.read_exact(&mut bytes).await.unwrap();
            let body: Value = if len == 0 {
                Value::Null
            } else {
                serde_json::from_slice(&bytes).unwrap()
            };
            assert_eq!(auth, body["variables"]["input"].is_object());
            Request {
                stream: reader.into_inner(),
                path,
                body,
            }
        })
        .await
        .expect("waiting for Keeper request")
    }
    async fn intents(&self, rows: Value) {
        let r = self.request().await;
        assert!(r.query().contains("userIntents"));
        r.reply(json!({"data":{"userIntents":rows}})).await;
    }
    async fn history(&self, rows: Value) {
        let r = self.request().await;
        assert!(r.query().contains("tradeHistory"));
        r.reply(json!({"data":{"perp":{"tradeHistory":rows}}}))
            .await;
    }
}

struct Request {
    stream: TcpStream,
    path: String,
    body: Value,
}
impl Request {
    fn query(&self) -> &str {
        self.body["query"].as_str().unwrap_or_default()
    }
    async fn reply(mut self, body: Value) {
        let text = body.to_string();
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\ngrpc-metadata-x-cosmos-block-height: 120\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            text.len()
        );
        self.stream.write_all(header.as_bytes()).await.unwrap();
        self.stream.write_all(text.as_bytes()).await.unwrap();
    }
}

async fn finish(child: Child, code: i32) -> Output {
    let out = timeout(LIMIT, child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out.status.code(), Some(code), "{out:?}");
    out
}
async fn result(child: Child, code: i32) -> Value {
    let out = finish(child, code).await;
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"))
}

fn row(step: &str) -> Value {
    json!({"intentKey":"K","evmAddress":ADDR,"execActor":"server","lifecycleStep":step,"kind":"OPEN_TRADE","body":{"orderType":"market","leverage":"2"},"txHash":HASH,"execBlock":123})
}
fn fill(change: &str) -> Value {
    json!({"id":8,"intentKey":"K","txHash":HASH,"tradeChangeType":change,"block":{"block":123},"marketOrder":{"orderExecBlock":123,"execPrice":"81000.50","collateralAmount":4000000},"trade":{"id":7,"trader":ADDR,"openBlock":{"block":123},"isOpen":true,"tradeType":"trade","openCollateralAmount":3900000,"leverage":2,"openPrice":81001,"perpBorrowing":{"collateralToken":{"symbol":"USDC"}}}})
}

#[tokio::test]
async fn pending_then_filled_scrubs_hash_and_excludes_resized_position() {
    let p = Profile::new().await;
    p.reserve();
    p.save(ADDR, HASH);
    let child = p.wait();
    p.intents(json!([row("pending_exec")])).await;
    p.intents(json!([row("exec_pass")])).await;
    let item = fill("position_opened");
    p.history(json!([item])).await;
    let r = p.request().await;
    assert!(r.query().contains("lastUpdatedBlock"));
    assert_eq!(r.body["variables"], json!({"trader":ADDR,"id":7}));
    let mut trade = item["trade"].clone();
    trade["lastUpdatedBlock"] = json!({"block":124});
    r.reply(json!({"data":{"perp":{"trade":trade}}})).await;
    let doc = result(child, 0).await;
    assert_eq!(doc["outcome"], "filled");
    assert!(!doc.to_string().contains(HASH));
    let receipt = &doc["receipt"];
    assert_eq!(receipt["requestTxHash"], "[redacted session token]");
    assert_eq!(receipt["requestBlock"], 123);
    assert_eq!(receipt["execution"]["historyId"], 8);
    assert_eq!(receipt["fill"]["escrowedCollateralUsd"], "4");
    assert_eq!(receipt["fill"]["price"], Value::Null);
    assert_eq!(receipt["fill"]["sizeCollateralBaseUnits"], Value::Null);
    assert_eq!(p.status("K"), "terminal");
}

#[cfg(unix)]
fn interrupt(child: &Child) {
    // SAFETY: the child is still owned and has not been reaped.
    assert_eq!(
        unsafe { libc::kill(child.id().unwrap() as i32, libc::SIGINT) },
        0
    );
}

#[cfg(unix)]
#[tokio::test]
async fn interrupted_fill_keeps_confirmed_receipt() {
    let p = Profile::new().await;
    p.reserve();
    let child = p.wait();
    p.intents(json!([row("exec_pass")])).await;
    p.history(json!([fill("position_opened")])).await;
    let held = p.request().await;
    assert!(held.query().contains("lastUpdatedBlock"));
    interrupt(&child);
    let doc = result(child, 0).await;
    assert_eq!(doc["outcome"], "filled");
    assert_eq!(doc["intentKey"], "K");
    assert_eq!(doc["receipt"]["execution"]["historyId"], 8);
    assert_eq!(doc["receipt"]["fill"]["price"], Value::Null);
    assert_eq!(p.status("K"), "terminal");
}

#[tokio::test]
async fn close_receipt_uses_only_matching_history_pnl() {
    let p = Profile::new().await;
    let child = p.wait();
    let mut intent = row("exec_pass");
    intent["kind"] = json!("CLOSE_POSITION");
    p.intents(json!([intent])).await;
    let mut item = fill("position_closed_user");
    item["trade"]["isOpen"] = json!(false);
    item["trade"]["closeBlock"] = json!({"block":123});
    item["trade"]["closePrice"] = json!("81000.12");
    p.history(json!([item])).await;
    p.history(json!([{"id":9,"tradeChangeType":"position_closed_user","grossPricePnlCollateral":100,"grossPricePnlPct":1},{"id":8,"tradeChangeType":"position_closed_user","grossPricePnlCollateral":-1500000,"grossPricePnlPct":"-0.15"}])).await;
    let doc = result(child, 0).await;
    let fill = &doc["receipt"]["fill"];
    assert_eq!(fill["price"], "81000.12");
    assert_eq!(fill["oraclePrice"], "81000.50");
    assert_eq!(fill["realizedPnl"]["usd"], "-1.5");
    assert_eq!(fill["realizedPnl"]["percent"], "-15");
}

#[tokio::test]
async fn wait_distinguishes_placement_adjustment_and_unexpected_execution() {
    for (kind, body, change, expected, exit) in [
        (
            "OPEN_TRADE",
            json!({"orderType":"limit"}),
            "limit_order_created",
            "placed",
            0,
        ),
        (
            "OPEN_TRADE",
            json!({"orderType":"stop"}),
            "stop_order_created",
            "placed",
            0,
        ),
        (
            "UPDATE_TRADE",
            json!({"requestedLeverage":"3"}),
            "tp_updated",
            "unexpected",
            1,
        ),
        (
            "UPDATE_TRADE",
            json!({"requestedLeverage":"3"}),
            "leverage_updated",
            "succeeded",
            0,
        ),
        (
            "CLOSE_POSITION",
            json!({}),
            "position_liquidated",
            "liquidated",
            1,
        ),
        (
            "DECREASE_POSITION_SIZE",
            json!({}),
            "trade_size_decrease",
            "filled",
            0,
        ),
    ] {
        let p = Profile::new().await;
        let child = p.wait();
        let mut intent = row("exec_pass");
        intent["kind"] = json!(kind);
        intent["body"] = body;
        p.intents(json!([intent])).await;
        let mut extra = fill("after_hours_risk_trigger");
        extra["id"] = json!(9);
        p.history(json!([extra, fill(change)])).await;
        let doc = result(child, exit).await;
        assert_eq!(doc["outcome"], expected);
        let receipt = &doc["receipt"];
        assert_eq!(receipt["execution"]["extraEffects"][0]["historyId"], 9);
        if expected == "placed" {
            assert_eq!(receipt["orderId"], 7);
        }
        if expected == "filled" {
            assert_eq!(receipt["fill"]["realizedPnl"], Value::Null);
        } else {
            assert_eq!(receipt["fill"], Value::Null);
        }
    }
}

#[tokio::test]
async fn ledger_absence_late_admission_and_terminal_are_ordered() {
    let p = Profile::new().await;
    p.reserve();
    let store = p.store();
    store
        .open_ledger()
        .unwrap()
        .execute("UPDATE intents SET created_at=100", [])
        .unwrap();
    for (now, expected) in [(110.0, "unknown"), (111.0, "absent")] {
        assert_eq!(
            store
                .mark_absent("K", &p.endpoint, ADDR, 10., Some(now))
                .unwrap()
                .unwrap(),
            expected
        );
    }
    let update = |state| {
        store
            .set_status("K", &p.endpoint, ADDR, state)
            .unwrap()
            .unwrap()
    };
    assert_eq!(update(IntentStatus::Accepted), "pending");
    assert!(
        store
            .reserve("B", &p.endpoint, ADDR, "OPEN_TRADE", "", true)
            .is_err()
    );
    assert!(
        store
            .pending("B", &p.endpoint, OTHER, "OPEN_TRADE", "")
            .is_ok()
    );
    assert_eq!(update(IntentStatus::Terminal), "terminal");
    for state in [
        IntentStatus::Accepted,
        IntentStatus::Pending,
        IntentStatus::NotSent,
    ] {
        assert_eq!(update(state), "terminal");
    }
    store
        .pending("C", &p.endpoint, ADDR, "OPEN_TRADE", "")
        .unwrap();
}

#[tokio::test]
async fn status_filters_foreign_rows_and_retries_unindexed_history() {
    let p = Profile::new().await;
    p.reserve();
    let status = || p.start(&["--json", "intent", "status", ADDR, "--key", "K"]);
    let child = status();
    let mut other = row("exec_pass");
    other["nibiAddress"] = json!(OTHER);
    let mut wrong = row("exec_fail");
    wrong["evmAddress"] = json!(OTHER);
    p.intents(json!([other, null, wrong])).await;
    assert_eq!(result(child, 0).await["userIntents"], json!([]));
    assert_eq!(p.status("K"), "unknown");
    let child = status();
    let mut pending = row("exec_fail");
    pending["errorCode"] = json!("market_order_outcome_not_indexed");
    p.intents(json!([pending])).await;
    let mut foreign = fill("position_opened");
    foreign["trade"]["trader"] = json!(OTHER);
    p.history(json!([foreign])).await;
    let mut wrong = fill("position_opened");
    wrong["intentKey"] = json!("other");
    p.history(json!([wrong])).await;
    assert_eq!(result(child, 0).await["outcome"], "pending");
    assert_eq!(p.status("K"), "pending");
    let child = status();
    p.intents(json!([pending])).await;
    let item = fill("position_opened");
    let r = p.request().await;
    assert_eq!(r.body["variables"]["offset"], 0);
    let mut page = vec![item.clone(); 25];
    page[24]["block"]["block"] = json!(122);
    r.reply(json!({"data":{"perp":{"tradeHistory":page}}}))
        .await;
    let doc = result(child, 0).await;
    assert_eq!(doc["matchedTradeHistory"].as_array().unwrap().len(), 1);
    assert_eq!(p.status("K"), "terminal");
}

const OPEN: &[&str] = &[
    "--json",
    "trade",
    "open",
    "--market",
    "3",
    "--side",
    "long",
    "--type",
    "limit",
    "--amount",
    "20",
    "--leverage",
    "2",
    "--price",
    "100",
    "--slippage",
    "1",
];

fn accepted(key: &str, kind: &Value) -> Value {
    json!({"data":{"recordUserIntent":{"intentKey":key,"kind":kind,"lifecycleStep":"jwt_pass","execActor":"server","evmAddress":ADDR}}})
}

impl Profile {
    async fn submission(&self) -> Request {
        let r = self.mutation(&fixture("mcp-trade-open-confirmation")).await;
        assert!(r.query().contains("recordUserIntent"), "{}", r.query());
        let key = r.body["variables"]["input"]["intentKey"].as_str().unwrap();
        assert_eq!(self.status(key), "unknown");
        r
    }
    fn fail_writes(&self) {
        self.store().open_ledger().unwrap().execute_batch("CREATE TRIGGER fail BEFORE UPDATE OF status ON intents BEGIN SELECT RAISE(ABORT, 'ledger write failed'); END;").unwrap();
    }
}

#[tokio::test]
async fn lost_admission_blocks_restart_until_reconciled() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let child = p.start(OPEN);
    let r = p.submission().await;
    let key = r.body["variables"]["input"]["intentKey"]
        .as_str()
        .unwrap()
        .to_owned();
    drop(r);
    let doc = result(child, 5).await;
    assert_eq!(doc["error"]["code"], "OUTCOME_UNKNOWN");
    assert_eq!(doc["error"]["intentKey"], key);
    assert!(!doc.to_string().contains(&p.endpoint));
    let retry = p
        .reads(
            &fixture("mcp-trade-open-confirmation"),
            result(p.start(OPEN), 1),
        )
        .await;
    assert!(retry.to_string().contains(&key), "{retry}");
    assert_eq!(p.status(&key), "unknown");
    let child = p.start(&["--json", "intent", "status", ADDR, "--key", &key]);
    let mut failed = row("exec_fail");
    failed["intentKey"] = json!(key);
    p.intents(json!([failed])).await;
    result(child, 0).await;
    assert_eq!(p.status(&key), "terminal");
    let child = p.start(OPEN);
    let next = p.submission().await;
    let second = next.body["variables"]["input"]["intentKey"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(key, second);
    next.reply(accepted(&second, &json!("OPEN_TRADE"))).await;
    assert_eq!(result(child, 0).await["intentKey"], second);
    assert_eq!(p.status(&second), "accepted");
}

#[tokio::test]
async fn ledger_write_failure_keeps_the_key_and_keeper_disposition() {
    for (ack, exit, code) in [
        (true, 5, "OUTCOME_UNKNOWN"),
        (false, 4, "ADMISSION_REJECTED"),
    ] {
        let p = Profile::new().await;
        p.save(ADDR, "fixture-token");
        p.fail_writes();
        let child = p.start(OPEN);
        let r = p.submission().await;
        let key = r.body["variables"]["input"]["intentKey"]
            .as_str()
            .unwrap()
            .to_owned();
        r.reply(if ack {
            accepted(&key, &json!("OPEN_TRADE"))
        } else {
            json!({"errors":[{"extensions":{"code":"INTENT_NOT_ACCEPTED"}}]})
        })
        .await;
        let doc = result(child, exit).await;
        let err = &doc["error"];
        assert_eq!(err["code"], code);
        assert_eq!(err["intentKey"], key);
        assert_eq!(err["retryable"], !ack);
        assert!(
            err["hint"]
                .as_str()
                .unwrap()
                .ends_with(&format!("intent status {ADDR} --key {key}"))
        );
        assert_eq!(p.status(&key), "unknown");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn interrupt_after_dispatch_and_during_wait_preserves_original_key() {
    for ack in [false, true] {
        let p = Profile::new().await;
        p.save(ADDR, "fixture-token");
        let mut args = OPEN.to_vec();
        if ack {
            args.push("--wait");
        }
        let child = p.start(&args);
        let r = p.submission().await;
        let key = r.body["variables"]["input"]["intentKey"]
            .as_str()
            .unwrap()
            .to_owned();
        let held = if ack {
            r.reply(accepted(&key, &json!("OPEN_TRADE"))).await;
            let poll = p.request().await;
            assert_eq!(poll.body["variables"]["key"], key);
            poll
        } else {
            r
        };
        interrupt(&child);
        let doc = result(child, 5).await;
        assert_eq!(doc["error"]["intentKey"], key);
        assert_eq!(doc["error"]["code"], "OUTCOME_UNKNOWN");
        assert_eq!(p.status(&key), if ack { "accepted" } else { "unknown" });
        drop(held);
    }
}

struct Mcp {
    child: Child,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
}
impl Mcp {
    async fn start(p: &Profile) -> Self {
        let mut child = p.start(&["mcp", "serve"]);
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut m = Self { child, lines };
        m.send(json!({"jsonrpc":"2.0","method":"initialize","id":1,"params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}})).await;
        assert_eq!(m.read().await["id"], 1);
        m.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await;
        m
    }
    async fn send(&mut self, msg: Value) {
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(format!("{msg}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn call(&mut self, id: u32, name: &str, args: Value) {
        self.send(json!({"jsonrpc":"2.0","method":"tools/call","id":id,"params":{"name":name,"arguments":args}})).await;
    }
    async fn preview(&mut self, id: u32, action: &str, mut args: Value) {
        args["action"] = json!(action);
        self.call(id, "preview", args).await;
    }
    async fn submit(&mut self, id: u32, action: &str, mut args: Value) {
        let tool = match action {
            "open" | "close" | "cancel" => format!("trade_{action}"),
            _ => {
                args["action"] = json!(action);
                "trade_adjust".into()
            }
        };
        self.call(id, &tool, args).await;
    }
    async fn read(&mut self) -> Value {
        let line = timeout(LIMIT, self.lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(!line.contains("fixture-token"));
        serde_json::from_str(&line).unwrap()
    }
    async fn answer(&mut self, id: u32) -> Value {
        let msg = self.read().await;
        assert_eq!(msg["id"], id, "{msg}");
        let content = &msg["result"]["structuredContent"];
        assert!(content.is_object(), "{msg}");
        assert_eq!(
            *content,
            serde_json::from_str::<Value>(msg["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap()
        );
        content.clone()
    }
}

#[tokio::test]
async fn mcp_wait_uses_one_deadline_and_returns_recovery_hint() {
    let p = Profile::new().await;
    p.reserve();
    let mut m = Mcp::start(&p).await;
    let start = Instant::now();
    m.call(2, "intent_wait", json!({"key":"K","timeout":1.0}))
        .await;
    let held = p.request().await;
    assert_eq!(held.body["variables"]["key"], "K");
    let doc = m.answer(2).await;
    assert!((0.95..3.0).contains(&start.elapsed().as_secs_f64()));
    assert_eq!(doc["code"], "OUTCOME_UNKNOWN");
    assert_eq!(
        doc["hint"],
        "Call intent_wait again with the same key and address. Do not resubmit."
    );
    assert_eq!(p.status("K"), "unknown");
    finish(m.child, 0).await;
}

#[tokio::test]
async fn locked_account_lookup_returns_unknown_on_both_surfaces() {
    let p = Profile::new().await;
    p.reserve();
    let lock = p.store().open_ledger().unwrap();
    lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let child = p.start(&["--json", "intent", "wait", "K", "--timeout", "0.15"]);
    let mut m = Mcp::start(&p).await;
    m.call(2, "intent_wait", json!({"key":"K","timeout":0.15}))
        .await;
    m.send(json!({"jsonrpc":"2.0","method":"ping","id":3}))
        .await;
    let a = m.read().await;
    let b = m.read().await;
    let (wait, ping) = if a["id"] == 3 { (b, a) } else { (a, b) };
    assert_eq!(ping["result"], json!({}));
    assert_eq!(
        wait["result"]["structuredContent"]["code"],
        "OUTCOME_UNKNOWN"
    );
    let doc = result(child, 5).await;
    assert_eq!(doc["error"]["code"], "OUTCOME_UNKNOWN");
    assert_eq!(doc["intentKey"], "K");
    lock.execute_batch("ROLLBACK").unwrap();
    assert_eq!(p.status("K"), "unknown");
    finish(m.child, 0).await;
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_cancel_releases_keeper_socket_and_sigint_exits_with_stdin_open() {
    let p = Profile::new().await;
    p.reserve();
    let mut m = Mcp::start(&p).await;
    m.call(2, "intent_wait", json!({"key":"K","timeout":55}))
        .await;
    let mut held = p.request().await;
    m.send(json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2}}))
        .await;
    assert_eq!(
        timeout(LIMIT, held.stream.read(&mut [0]))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert_eq!(p.status("K"), "unknown");
    let cancelled = m.read().await;
    assert_eq!(cancelled["id"], 2);
    let stdin = m.child.stdin.take().unwrap();
    interrupt(&m.child);
    let out = finish(m.child, 0).await;
    assert!(out.stderr.is_empty());
    assert!(m.lines.next_line().await.unwrap().is_none());
    drop(stdin);
}

// Reuse only the recorded read responses. Each test decides when to accept,
// refuse or drop the mutation, using the key generated by the binary.
fn fixture(name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(format!("tests/golden/{name}.json")).unwrap()).unwrap()
}

/// The arguments of a fixture's preview, without the action.
fn previewed(case: &Value) -> Value {
    let mut args = case["actions"][0]["mcp"][2]["request"]["params"]["arguments"].clone();
    args.as_object_mut().unwrap().remove("action");
    args
}

impl Request {
    async fn replay(self, case: &Value) {
        let response = case["http"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| {
                let path = entry["path"]
                    .as_str()
                    .unwrap()
                    .trim_start_matches("<SCOPE>")
                    .split('?')
                    .next()
                    .unwrap();
                self.path.split('?').next() == Some(path)
                    && entry["request"]["query"] == self.body["query"]
            })
            .unwrap_or_else(|| panic!("unexpected {} {}", self.path, self.query()));
        self.reply(serde_json::from_str(response["response"].as_str().unwrap()).unwrap())
            .await;
    }
}

impl Profile {
    async fn reads<T>(&self, case: &Value, done: impl Future<Output = T>) -> T {
        tokio::pin!(done);
        loop {
            tokio::select! {
                answer = &mut done => return answer,
                r = self.request() => {
                    assert!(!r.query().contains("mutation"), "unexpected submission");
                    r.replay(case).await;
                }
            }
        }
    }
    async fn mutation(&self, case: &Value) -> Request {
        loop {
            let r = self.request().await;
            if r.query().contains("recordUserIntent") {
                return r;
            }
            r.replay(case).await;
        }
    }
}

async fn confirm(name: &str) {
    let case = fixture(name);
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let mut m = Mcp::start(&p).await;
    let steps = &case["actions"][0]["mcp"];
    let preview = &steps[2]["request"]["params"];
    let trade = &steps[3]["request"]["params"];
    m.call(
        2,
        preview["name"].as_str().unwrap(),
        preview["arguments"].clone(),
    )
    .await;
    let doc = p.reads(&case, m.answer(2)).await;
    assert!(doc["previewDigest"].is_string(), "{doc}");
    let mut args = trade["arguments"].clone();
    args["preview_digest"] = doc["previewDigest"].clone();
    if !doc["referencePrice"].is_null() {
        args["reference_price"] = doc["referencePrice"].clone();
    }
    m.call(3, trade["name"].as_str().unwrap(), args.clone())
        .await;
    let r = tokio::select! {
        r = p.mutation(&case) => r,
        err = m.answer(3) => panic!("confirmation failed: {err}")
    };
    let input = &r.body["variables"]["input"];
    let key = input["intentKey"].as_str().unwrap().to_owned();
    assert_eq!(p.status(&key), "unknown");
    let intent = &input["intent"];
    let kind = intent["kind"].clone();
    assert_eq!(kind, doc["intent"]["kind"]);
    assert_eq!(intent["target"], doc["intent"]["target"]);
    let mut expected = doc["intent"]["body"].clone();
    if kind == "OPEN_TRADE" {
        expected["intentPrice"] = doc["referencePrice"].clone();
    }
    assert_eq!(intent["body"], expected);
    r.reply(accepted(&key, &kind)).await;
    let answer = m.answer(3).await;
    assert_eq!(answer["status"], "accepted");
    assert_eq!(answer["intentKey"], key);
    assert_eq!(p.status(&key), "accepted");
    if kind == "OPEN_TRADE" {
        m.call(4, "trade_open", args).await;
        let refusal = p.reads(&case, m.answer(4)).await;
        assert_eq!(refusal["code"], "RECENT_OPEN_PENDING");
        assert!(refusal.to_string().contains(&key));
    }
    finish(m.child, 0).await;
}

#[tokio::test]
async fn mcp_open_confirms_preview_once() {
    confirm("mcp-trade-open-confirmation").await
}
#[tokio::test]
async fn mcp_close_confirms_preview() {
    confirm("mcp-trade-close-confirmation").await
}
#[tokio::test]
async fn mcp_margin_confirms_preview() {
    confirm("mcp-trade-margin-confirmation").await
}
#[tokio::test]
async fn mcp_leverage_confirms_preview() {
    confirm("mcp-trade-leverage-confirmation").await
}
#[tokio::test]
async fn mcp_tpsl_confirms_preview() {
    confirm("mcp-trade-tpsl-confirmation").await
}
#[tokio::test]
async fn mcp_partial_close_confirms_preview() {
    confirm("trade-partial-close-mcp-changed-leverage").await
}

#[tokio::test]
async fn split_history_headers_reset_inactivity_deadline() {
    use sai_core::log::{EventContext, Surface};
    let p = Profile::new().await;
    p.reserve();
    let store = p.store();
    let status = sai_core::reconcile::reconcile(
        &p.endpoint,
        ADDR,
        Some("K"),
        Duration::from_secs(2),
        &store,
        EventContext::new(None, Surface::Cli, None),
    );
    let server = async {
        let mut pending = row("exec_fail");
        pending["errorCode"] = json!("market_order_outcome_not_indexed");
        p.intents(json!([pending])).await;
        let mut r = p.request().await;
        assert!(r.query().contains("tradeHistory"));
        let body = json!({"data":{"perp":{"tradeHistory":[fill("position_opened")]}}}).to_string();
        r.stream.set_nodelay(true).unwrap();
        // Advance the socket timer on this reactor only. Each header arrives
        // within two seconds, but the complete response takes 2.4 virtual seconds.
        tokio::time::pause();
        for part in ["HTTP/1.1 200 OK\r\n", "Content-Type: application/json\r\n"] {
            r.stream.write_all(part.as_bytes()).await.unwrap();
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_millis(1200)).await;
        }
        r.stream
            .write_all(format!("Content-Length: {}\r\n\r\n{body}", body.len()).as_bytes())
            .await
            .unwrap();
        tokio::time::resume();
    };
    let (out, ()) = tokio::join!(status, server);
    assert_eq!(out.unwrap()["outcome"], "terminal-filled");
    assert_eq!(p.status("K"), "terminal");
}

#[tokio::test]
async fn cli_dropped_reads_keep_unknown_key_and_recovery_command() {
    let p = Profile::new().await;
    p.reserve();
    let wait = result(
        p.start(&["--json", "intent", "wait", "K", "--timeout", "0.5"]),
        5,
    );
    tokio::pin!(wait);
    let doc = loop {
        tokio::select! {
            doc = &mut wait => break doc,
            r = p.request() => assert!(r.query().contains("userIntents")),
        }
    };
    assert_eq!(doc["outcome"], "unknown");
    assert_eq!(doc["code"], "OUTCOME_UNKNOWN");
    assert_eq!(doc["error"]["intentKey"], "K");
    let hint = doc["hint"].as_str().unwrap();
    assert!(hint.contains("SAI_RECONCILE_ENDPOINT"));
    assert!(!hint.contains(&p.endpoint));
    assert!(hint.ends_with(&format!("intent wait K --addr {ADDR}")));
    assert_eq!(p.status("K"), "unknown");
}

#[tokio::test]
async fn wait_reports_definitive_failures_and_aged_absence() {
    for (status, outcome, code, exit) in [
        (IntentStatus::NotSent, "not_sent", "NOT_SENT", 4),
        (IntentStatus::Rejected, "rejected", "ADMISSION_REJECTED", 4),
        (IntentStatus::Unknown, "absent", "KEEPER_ERROR", 1),
        (IntentStatus::Accepted, "failed", "KEEPER_ERROR", 1),
    ] {
        let p = Profile::new().await;
        p.reserve();
        p.store()
            .set_status("K", &p.endpoint, ADDR, status)
            .unwrap();
        p.store()
            .open_ledger()
            .unwrap()
            .execute("UPDATE intents SET created_at=1", [])
            .unwrap();
        let child = p.wait();
        match status {
            IntentStatus::Unknown => p.intents(json!([])).await,
            IntentStatus::Accepted => p.intents(json!([row("exec_fail")])).await,
            _ => {}
        }
        let doc = result(child, exit).await;
        assert_eq!(doc["outcome"], outcome);
        assert_eq!(doc["error"]["code"], code);
        assert_eq!(doc["error"]["retryable"], exit == 4);
        p.store()
            .pending("retry", &p.endpoint, ADDR, "OPEN_TRADE", "")
            .unwrap();
    }
}

#[tokio::test]
async fn intent_wait_usage_and_defaults() {
    let p = Profile::new().await;
    let out = finish(p.start(&["intent", "wait", "--help"]), 0).await;
    let help = String::from_utf8(out.stdout).unwrap();
    assert!(help.contains("ADDR --key KEY"));
    assert!(help.contains("[default: 60.0]"));
    assert_eq!(sai_core::wait::DEFAULT_TIMEOUT, 60.);
    for (value, exit) in [("0", 1), ("-1", 1), ("nan", 1), ("inf", 1), ("none", 2)] {
        let doc = result(
            p.start(&["--json", "intent", "wait", "K", "--timeout", value]),
            exit,
        )
        .await;
        assert_eq!(doc["error"]["code"], "INVALID_REQUEST");
    }
}

#[tokio::test]
async fn malformed_trade_inputs_fail_before_account_or_keeper_lookup() {
    let p = Profile::new().await;
    for args in [
        &["close", "3٣"][..],
        &["cancel", "+7"],
        &["tpsl", "7", "--take-profit", "3٣"],
        &["tpsl", "7", "--stop-loss", "3٣"],
        &["leverage", "7", "--leverage", "3٣"],
        &["margin", "7", "--direction", "add", "--amount", "3٣"],
        &["partial-close", "7", "--percent", "３"],
        &[
            "open",
            "--market",
            "3",
            "--side",
            "long",
            "--type",
            "limit",
            "--amount",
            "3٣",
            "--leverage",
            "2",
            "--price",
            "100",
            "--slippage",
            "1",
        ],
    ] {
        let mut cmd = vec!["--json", "trade"];
        cmd.extend_from_slice(args);
        cmd.push("--dry-run");
        let out = finish(p.start(&cmd), 2).await;
        assert!(out.stderr.is_empty());
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["error"]["code"], "INVALID_REQUEST");
        if matches!(args[0], "tpsl" | "leverage" | "margin" | "open") {
            assert!(
                doc["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("expected a decimal"),
                "{doc}"
            );
        }
    }
    assert!(!p.home.path().join("trader/intents.sqlite3").exists());
}

#[tokio::test]
async fn mcp_validation_hides_values_and_logs_only_metadata() {
    let p = Profile::new().await;
    let mut m = Mcp::start(&p).await;
    m.call(
        2,
        "preview",
        json!({"action":"close","trade_id":"marked-value","addr":ADDR,"marked-field":{"nested":["marked-private"]}}),
    )
    .await;
    let msg = m.read().await;
    assert_eq!(msg["result"]["isError"], true);
    assert!(!msg.to_string().contains("marked-"));
    m.call(3, "trade_close", json!({"trade_id":"marked-value"}))
        .await;
    assert_eq!(m.answer(3).await["code"], "SIGNED_OUT");
    p.save(ADDR, "fixture-token");
    let case = fixture("mcp-trade-open-confirmation");
    let mut args = case["actions"][0]["mcp"][3]["request"]["params"]["arguments"].clone();
    args.as_object_mut().unwrap().remove("reference_price");
    for (i, value) in [
        json!(3),
        json!("003"),
        json!(-3),
        json!(" 3"),
        json!("01_1"),
        json!("+02"),
        json!("٣"),
        json!(3.0),
        json!(true),
        json!([]),
    ]
    .into_iter()
    .enumerate()
    {
        args["market_id"] = value;
        let id = 4 + i as u32;
        m.call(id, "trade_open", args.clone()).await;
        if i < 2 {
            let doc = m.answer(id).await;
            assert_eq!(doc["code"], "INVALID_REQUEST");
            assert!(
                doc["error"]
                    .as_str()
                    .unwrap()
                    .starts_with("reference_price is required")
            );
        } else {
            let msg = m.read().await;
            assert_eq!(msg["result"]["isError"], true);
            assert!(msg["result"].get("structuredContent").is_none());
            assert!(msg.to_string().contains("ASCII digits"));
        }
    }
    let out = finish(m.child, 0).await;
    assert!(!String::from_utf8(out.stderr).unwrap().contains("marked-"));
    let mut calls = vec![];
    for entry in std::fs::read_dir(p.home.path().join("logs")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "jsonl") {
            let logs = std::fs::read_to_string(path).unwrap();
            assert!(!logs.contains("marked-") && !logs.contains("fixture-token"));
            for line in logs.lines() {
                let event: Value = serde_json::from_str(line).unwrap();
                if event["event"] == "mcp.tool_call" && event["tool"] == "preview" {
                    calls.push(event);
                }
            }
        }
    }
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0]["arguments"],
        json!({"action":"[redacted]","trade_id":{"type":"string","length":12},"addr":"[redacted]"})
    );
    assert_eq!(calls[0]["operation"], "preview_close");
    assert_eq!(
        calls[0]["unknownArgumentMetadata"],
        json!([{"type":"object","length":1}])
    );
}

#[tokio::test]
async fn mcp_switch_survives_legacy_cleanup_failure_and_rejects_old_preview() {
    let p = Profile::new().await;
    p.save(OTHER, "other-fixture-token");
    p.save(ADDR, "fixture-token");
    let case = fixture("mcp-trade-open-confirmation");
    let mut m = Mcp::start(&p).await;
    let mut args = previewed(&case);
    m.preview(2, "open", args.clone()).await;
    let preview = p.reads(&case, m.answer(2)).await;
    assert_eq!(preview["addr"], ADDR);
    std::fs::create_dir(p.home.path().join("trader/session.json")).unwrap();
    m.call(3, "auth_use", json!({"addr":OTHER})).await;
    let switched = m.answer(3).await;
    assert!(
        switched["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["active"] == true && a["addr"] == OTHER)
    );
    assert_eq!(p.store().load_session(None).unwrap().addr(), OTHER);
    args["preview_digest"] = preview["previewDigest"].clone();
    args["reference_price"] = preview["referencePrice"].clone();
    m.call(4, "trade_open", args).await;
    let refused = p.reads(&case, m.answer(4)).await;
    assert_eq!(refused["code"], "PREVIEW_MISMATCH");
    assert!(
        p.store()
            .list_pending(&p.endpoint, OTHER)
            .unwrap()
            .is_empty()
    );
    finish(m.child, 0).await;
}

#[tokio::test]
async fn public_status_preserves_keeper_codes_without_private_details() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let mut rows = vec![];
    for (kind, actor, step, codes) in [
        (
            "OPEN_TRADE",
            "user",
            "sign_failed",
            &[
                "intent_validation_failed",
                "chain_switch_failed",
                "gas_estimation_failed",
                "wallet_sign_failed",
                "chain_mismatch",
                "request_pending",
                "sign_failed_unknown",
            ][..],
        ),
        ("OPEN_TRADE", "user", "sign_reject", &["wallet_rejected"]),
        (
            "OPEN_TRADE",
            "user",
            "jwt_failed",
            &["intent_auth_rejected", "jwt_failed"],
        ),
        (
            "OPEN_TRADE",
            "user",
            "exec_req_fail",
            &["rpc_submission_failed"],
        ),
        (
            "WITHDRAW_USD",
            "server",
            "exec_req_fail",
            &["withdraw_evm_unconfigured", "invalid_withdraw"],
        ),
        (
            "OPEN_TRADE",
            "server",
            "exec_fail",
            &[
                "market_order_expired",
                "market_order_fill_failed",
                "market_order_trading_paused",
                "market_order_market_closed",
                "market_order_trade_not_open",
                "chain_execution_failed",
                "simulation_failed",
            ],
        ),
    ] {
        for code in codes {
            rows.push(json!({"evmAddress":ADDR,"intentKey":format!("20260101T000000000Z_{:016}",rows.len()),"kind":kind,"execActor":actor,"lifecycleStep":step,"errorCode":code,"errorMsg":"private-diagnostic fixture-token","extra":"private-diagnostic","execBlockTs":"2026-01-01T00:00:00Z"}));
        }
    }
    let child = p.start(&["--json", "intent", "status", ADDR]);
    p.intents(json!(rows)).await;
    let doc = result(child, 0).await;
    let mut m = Mcp::start(&p).await;
    m.call(2, "intent_status", json!({"addr":ADDR})).await;
    p.intents(json!(rows)).await;
    let response = m.answer(2).await;
    assert_eq!(response["userIntents"], doc["userIntents"]);
    assert_eq!(doc["userIntents"].as_array().unwrap().len(), rows.len());
    assert!(!doc.to_string().contains("private-diagnostic"));
    for (i, original) in rows.iter().enumerate() {
        let public = &doc["userIntents"][i];
        for field in [
            "execActor",
            "lifecycleStep",
            "kind",
            "errorCode",
            "execBlockTs",
        ] {
            assert_eq!(public[field], original[field]);
        }
        assert_eq!(public["errorMsg"], "Keeper reported an intent error.");
    }
    finish(m.child, 0).await;
}

#[tokio::test]
async fn cli_confirmation_uses_digest_before_reserving_and_waits_on_submitted_key() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let case = fixture("trade-partial-close-mcp-changed-leverage");
    let args = ["--json", "trade", "partial-close", "7", "--percent", "50"];
    let run = |options: &[&str]| p.start(&[args.as_slice(), options].concat());
    let preview = p.reads(&case, result(run(&["--dry-run"]), 0)).await;
    let digest = preview["previewDigest"].as_str().unwrap();
    let err = p
        .reads(&case, result(run(&["--preview-digest", "stale"]), 4))
        .await;
    assert_eq!(err["error"]["code"], "PREVIEW_MISMATCH");
    assert!(
        p.store()
            .list_pending(&p.endpoint, ADDR)
            .unwrap()
            .is_empty()
    );
    let child = run(&["--preview-digest", digest, "--wait"]);
    let r = p.mutation(&case).await;
    let input = &r.body["variables"]["input"];
    let key = input["intentKey"].as_str().unwrap().to_owned();
    assert_eq!(input["intent"]["body"], preview["intent"]["body"]);
    assert_eq!(input["intent"]["target"], preview["intent"]["target"]);
    r.reply(accepted(&key, &preview["intent"]["kind"])).await;
    let poll = p.request().await;
    assert_eq!(poll.body["variables"]["key"], key);
    let mut intent = row("exec_pass");
    intent["intentKey"] = json!(key);
    intent["kind"] = preview["intent"]["kind"].clone();
    poll.reply(json!({"data":{"userIntents":[intent]}})).await;
    let mut item = fill("trade_size_decrease");
    item["intentKey"] = json!(key);
    p.history(json!([item])).await;
    let doc = result(child, 0).await;
    assert_eq!(doc["intentKey"], key);
    assert_eq!(doc["outcome"], "filled");
    assert_eq!(p.status(&key), "terminal");
}

#[tokio::test]
async fn mcp_wait_limit_and_tool_arguments_are_public_contracts() {
    let p = Profile::new().await;
    let mut m = Mcp::start(&p).await;
    m.send(json!({"jsonrpc":"2.0","method":"tools/list","id":2}))
        .await;
    let msg = m.read().await;
    let tools = msg["result"]["tools"].as_array().unwrap();
    let wait = tools.iter().find(|t| t["name"] == "intent_wait").unwrap();
    assert!(
        wait["description"]
            .as_str()
            .unwrap()
            .contains("Defaults to 10 and is capped at 55.")
    );
    for tool in tools {
        assert!(!tool["description"].as_str().unwrap().is_empty());
        for name in tool["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .keys()
        {
            assert!(!matches!(
                name.as_str(),
                "token" | "passphrase" | "session_token"
            ));
        }
    }
    finish(m.child, 0).await;
}

fn change(case: &mut Value, operation: &str, pointer: &str, value: Value) {
    let mut count = 0;
    for i in 0..case["wire"].as_array().unwrap().len() {
        if case["wire"][i] != operation {
            continue;
        }
        let response = &mut case["http"][i]["response"];
        let mut data: Value = serde_json::from_str(response.as_str().unwrap()).unwrap();
        *data.pointer_mut(pointer).unwrap() = value.clone();
        *response = json!(data.to_string());
        count += 1;
    }
    assert!(count > 0);
}

#[tokio::test]
async fn mcp_open_refuses_corrupt_ledger_without_overwriting_it() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let case = fixture("mcp-trade-open-confirmation");
    let mut m = Mcp::start(&p).await;
    let mut args = previewed(&case);
    m.preview(2, "open", args.clone()).await;
    let preview = p.reads(&case, m.answer(2)).await;
    let path = p.home.path().join("trader/intents.sqlite3");
    std::fs::write(&path, b"corrupt ledger fixture").unwrap();
    args["preview_digest"] = preview["previewDigest"].clone();
    args["reference_price"] = preview["referencePrice"].clone();
    m.call(3, "trade_open", args).await;
    let refused = p.reads(&case, m.answer(3)).await;
    assert_eq!(refused["code"], "INTERNAL_ERROR");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("Nothing was sent")
    );
    assert_eq!(std::fs::read(path).unwrap(), b"corrupt ledger fixture");
    finish(m.child, 0).await;
}

#[tokio::test]
async fn mcp_refuses_changed_oracle() {
    check_changed_preview([
        (
            "close",
            "get_exchange_rate",
            "/data/base_last_update_time",
            Value::Null,
        ),
        (
            "close",
            "get_exchange_rate",
            "/data/base_per_quote",
            Value::Null,
        ),
    ])
    .await;
}

#[tokio::test]
async fn mcp_refuses_changed_balance() {
    check_changed_preview([
        (
            "margin",
            "get_exchange_balance",
            "/data/available_to_trade",
            json!("0"),
        ),
        (
            "leverage",
            "get_exchange_balance",
            "/data/available_to_trade",
            json!("0"),
        ),
    ])
    .await;
}

#[tokio::test]
async fn mcp_refuses_changed_route_or_owner() {
    check_changed_preview([
        (
            "tpsl",
            "oneClickTrading",
            "/data/oneClickTrading/contractAddress",
            json!("nibi1new"),
        ),
        ("close", "get_trade_raw", "/data/user", json!(OTHER)),
    ])
    .await;
}

async fn check_changed_preview(changes: [(&str, &str, &str, Value); 2]) {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let mut m = Mcp::start(&p).await;
    for (i, (action, operation, path, value)) in changes.into_iter().enumerate() {
        let mut case = fixture(&format!("mcp-trade-{action}-confirmation"));
        if action == "margin" {
            let leverage = fixture("mcp-trade-leverage-confirmation");
            case["http"] = leverage["http"].clone();
            case["wire"] = leverage["wire"].clone();
        }
        let mut args = previewed(&case);
        let id = 2 + i as u32 * 2;
        m.preview(id, action, args.clone()).await;
        let preview = p.reads(&case, m.answer(id)).await;
        assert!(preview["previewDigest"].is_string());
        args["preview_digest"] = preview["previewDigest"].clone();
        change(&mut case, operation, path, value);
        if operation == "oneClickTrading" {
            for entry in case["http"].as_array_mut().unwrap() {
                entry["path"] = json!(
                    entry["path"]
                        .as_str()
                        .unwrap()
                        .replace("nibi1syntheticfixture", "nibi1new")
                );
            }
        }
        m.submit(id + 1, action, args).await;
        let refusal = p.reads(&case, m.answer(id + 1)).await;
        assert!(
            matches!(
                refusal["code"].as_str(),
                Some("PREVIEW_MISMATCH" | "INVALID_REQUEST")
            ),
            "{action} {refusal}"
        );
        assert!(
            p.store()
                .list_pending(&p.endpoint, ADDR)
                .unwrap()
                .is_empty()
        );
    }
    finish(m.child, 0).await;
}

#[tokio::test]
async fn logout_during_price_refresh_cannot_submit() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let case = fixture("mcp-trade-open-confirmation");
    let child = p.start(&[
        "--json",
        "trade",
        "open",
        "--market",
        "3",
        "--side",
        "long",
        "--type",
        "market",
        "--amount",
        "20",
        "--leverage",
        "2",
        "--slippage",
        "1",
    ]);
    let first = p.request().await;
    assert!(first.query().contains("borrowings"));
    p.store().delete_session(None).unwrap();
    first.replay(&case).await;
    let doc = p.reads(&case, result(child, 6)).await;
    assert_eq!(doc["error"]["code"], "SIGNED_OUT");
    assert!(
        p.store()
            .list_pending(&p.endpoint, ADDR)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn market_open_refuses_moved_price_then_submits_fresh_confirmation() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let mut case = fixture("mcp-trade-open-confirmation");
    let mut m = Mcp::start(&p).await;
    let mut args = previewed(&case);
    m.preview(2, "open", args.clone()).await;
    let preview = p.reads(&case, m.answer(2)).await;
    args["preview_digest"] = preview["previewDigest"].clone();
    args["reference_price"] = preview["referencePrice"].clone();
    let markets: Value =
        serde_json::from_str(case["http"][0]["response"].as_str().unwrap()).unwrap();
    let index = markets["data"]["perp"]["borrowings"]
        .as_array()
        .unwrap()
        .iter()
        .position(|m| m["marketId"] == 3 && m["collateralToken"]["id"] == 1)
        .unwrap();
    change(
        &mut case,
        "borrowings",
        &format!("/data/perp/borrowings/{index}/price"),
        json!(80000),
    );
    m.call(3, "trade_open", args.clone()).await;
    let refusal = p.reads(&case, m.answer(3)).await;
    assert_eq!(refusal["code"], "PRICE_MOVED", "{refusal}");
    assert!(
        p.store()
            .list_pending(&p.endpoint, ADDR)
            .unwrap()
            .is_empty()
    );
    args["reference_price"] = refusal["preview"]["referencePrice"].clone();
    args["preview_digest"] = refusal["preview"]["previewDigest"].clone();
    m.call(4, "trade_open", args).await;
    let r = p.mutation(&case).await;
    let input = &r.body["variables"]["input"];
    assert_eq!(input["intent"]["body"]["intentPrice"], "80000");
    let key = input["intentKey"].as_str().unwrap().to_owned();
    drop(r);
    let unknown = m.answer(4).await;
    assert_eq!(unknown["code"], "OUTCOME_UNKNOWN");
    assert_eq!(unknown["intentKey"], key);
    assert_eq!(p.status(&key), "unknown");
    finish(m.child, 0).await;
}

#[tokio::test]
async fn invalid_history_or_intent_data_never_clears_a_reservation() {
    let p = Profile::new().await;
    p.reserve();
    let status = || p.start(&["--json", "intent", "status", ADDR, "--key", "K"]);
    let child = status();
    p.intents(json!({"not":"a list"})).await;
    result(child, 0).await;
    assert_eq!(p.status("K"), "unknown");
    let mut pending = row("exec_fail");
    pending["errorCode"] = json!("market_order_outcome_not_indexed");
    for hash in [HASH, &"ø".repeat(32)] {
        let child = status();
        pending["txHash"] = json!(hash);
        p.intents(json!([pending])).await;
        let mut item = fill("position_opened");
        item["txHash"] = json!(hash);
        p.history(if hash == HASH {
            json!({})
        } else {
            json!([item])
        })
        .await;
        assert_eq!(result(child, 0).await["outcome"], "pending");
        assert_eq!(p.status("K"), "pending");
    }
}

#[tokio::test]
async fn history_scan_retries_once_with_five_page_cap() {
    let p = Profile::new().await;
    p.reserve();
    let child = p.start(&["--json", "intent", "status", ADDR, "--key", "K"]);
    let mut pending = row("exec_fail");
    pending["errorCode"] = json!("market_order_outcome_not_indexed");
    p.intents(json!([pending])).await;
    for offset in [0, 25, 50, 75, 0] {
        let r = p.request().await;
        assert_eq!(r.body["variables"]["offset"], offset);
        let page = vec![json!({"id":false,"intentKey":"different"}); 25];
        r.reply(json!({"data":{"perp":{"tradeHistory":page}}}))
            .await;
    }
    assert_eq!(result(child, 0).await["outcome"], "pending");
    assert_eq!(p.status("K"), "pending");
}

#[tokio::test]
async fn mcp_wait_saturation_keeps_auth_and_short_requests_available() {
    let p = Profile::new().await;
    p.reserve();
    p.save(ADDR, "fixture-token");
    let mut m = Mcp::start(&p).await;
    let mut held = vec![];
    for id in 2..10 {
        m.call(id, "intent_wait", json!({"key":"K","timeout":55}))
            .await;
        held.push(p.request().await);
    }
    m.call(10, "auth_use", json!({"addr":"fixture-mcp-addr"}))
        .await;
    let rejected = m.answer(10).await;
    assert_eq!(rejected["code"], "INVALID_REQUEST");
    assert!(!rejected.to_string().contains("fixture-mcp-addr"));
    m.call(11, "intent_wait", json!({"key":"K","timeout":1}))
        .await;
    p.intents(json!([row("exec_fail")])).await;
    assert_eq!(m.answer(11).await["outcome"], "failed");
    finish(m.child, 0).await;
    assert_eq!(p.status("K"), "terminal");
}

#[tokio::test]
async fn cancel_refuses_a_filled_closed_or_foreign_order() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    for (field, value) in [
        ("trade_type", json!("trade")),
        ("is_open", json!(false)),
        ("user", json!(OTHER)),
        ("user_trade_index", json!("UserTradeIndex(8)")),
    ] {
        let mut case = fixture("trade-cancel");
        change(&mut case, "get_trade_raw", &format!("/data/{field}"), value);
        let child = p.start(&["--json", "trade", "cancel", "7", "--wait"]);
        let doc = p.reads(&case, result(child, 1)).await;
        assert_eq!(doc["error"]["code"], "INVALID_REQUEST");
        assert!(
            p.store()
                .list_pending(&p.endpoint, ADDR)
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn margin_cap_is_quote_only_and_rejects_subunit_room() {
    let p = Profile::new().await;
    let out = finish(p.start(&["trade", "margin", "--help"]), 0).await;
    let help = String::from_utf8(out.stdout)
        .unwrap()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        help.contains("Cap the margin quote only. Actual collateral in USD can exceed this cap.")
    );
    p.save(ADDR, "fixture-token");
    let child = p.start(&[
        "--json",
        "trade",
        "margin",
        "7",
        "--direction",
        "add",
        "--amount",
        "1",
        "--max-collateral-usd",
        "10.0000001",
        "--dry-run",
    ]);
    let doc = p
        .reads(&fixture("mcp-trade-margin-confirmation"), result(child, 1))
        .await;
    assert!(
        doc["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no room to add margin"),
        "{doc}"
    );
}

#[tokio::test]
async fn signed_out_mcp_open_is_informational_and_has_no_digest() {
    let p = Profile::new().await;
    let mut m = Mcp::start(&p).await;
    let case = fixture("mcp-trade-open-confirmation");
    let args = previewed(&case);
    m.preview(2, "open", args).await;
    let doc = p.reads(&case, m.answer(2)).await;
    assert_eq!(doc["confirmationStatus"], "informational");
    assert!(doc["addr"].is_null() && doc.get("previewDigest").is_none());
    m.preview(
        3,
        "margin",
        json!({"trade_id":7,"direction":"add","amount":"1"}),
    )
    .await;
    assert_eq!(m.answer(3).await["code"], "SIGNED_OUT");
    finish(m.child, 0).await;
}

#[tokio::test]
async fn refused_connection_releases_only_a_successfully_updated_reservation() {
    use sai_core::{
        errors::Code,
        log::{EventContext, Surface},
        trade::{OpenTrade, OrderType, Side, SubmitOptions, Trading},
    };
    for fail in [false, true] {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let mut p = Profile::new().await;
        p.endpoint = format!("http://{}/query", socket.local_addr().unwrap());
        p.save(ADDR, "fixture-token");
        if fail {
            p.fail_writes();
        }
        let store = p.store();
        let trading = Trading::new(
            &p.endpoint,
            &store,
            EventContext::new(None, Surface::Cli, None),
        );
        let session = trading.load_session(None).unwrap();
        let open = OpenTrade {
            market: "3",
            side: Side::Long,
            order_type: OrderType::Limit,
            amount: "20",
            price: Some("100"),
            leverage: "2",
            slippage: "1",
            take_profit: None,
            stop_loss: None,
        }
        .preview()
        .unwrap();
        let error = trading
            .submit(&session, &open, SubmitOptions::default())
            .await
            .err()
            .unwrap();
        assert_eq!(error.code, Code::NotSent);
        assert!(error.retryable());
        let key = error.intent_key.unwrap();
        assert_eq!(p.status(&key), if fail { "unknown" } else { "not_sent" });
        assert_eq!(
            store.check_open_pending(&p.endpoint, ADDR, false).is_err(),
            fail
        );
    }
}

#[tokio::test]
async fn mismatched_acknowledgement_never_releases_the_key() {
    for (field, value) in [
        ("execActor", "user"),
        ("lifecycleStep", "exec_pass"),
        ("evmAddress", OTHER),
        ("intentKey", "other"),
    ] {
        let p = Profile::new().await;
        p.save(ADDR, "fixture-token");
        let child = p.start(OPEN);
        let r = p.submission().await;
        let key = r.body["variables"]["input"]["intentKey"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut response = accepted(&key, &json!("OPEN_TRADE"));
        response["data"]["recordUserIntent"][field] = json!(value);
        r.reply(response).await;
        let doc = result(child, 5).await;
        assert_eq!(doc["error"]["intentKey"], key);
        assert_eq!(p.status(&key), "unknown");
    }
}

#[tokio::test]
async fn market_confirmation_rejects_missing_price_and_zero_slippage_before_reads() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    for (price, slippage, exit) in [(None, "1", 1), (Some("0"), "1", 1), (Some("100"), "0", 2)] {
        let mut args = vec![
            "--json",
            "trade",
            "open",
            "--market",
            "3",
            "--side",
            "long",
            "--type",
            "market",
            "--amount",
            "20",
            "--leverage",
            "2",
            "--slippage",
            slippage,
            "--preview-digest",
            "stale",
        ];
        if let Some(value) = price {
            args.extend(["--price", value]);
        }
        let doc = result(p.start(&args), exit).await;
        assert_eq!(doc["error"]["code"], "INVALID_REQUEST");
    }
    assert!(
        p.store()
            .list_pending(&p.endpoint, ADDR)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn mcp_recovers_after_invalid_or_oversized_frames() {
    use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
    let p = Profile::new().await;
    let mut m = Mcp::start(&p).await;
    m.send(json!({"jsonrpc":"2.0","id":2,"method":"fixture/unknown"}))
        .await;
    m.call(3, "market_read", json!([])).await;
    for id in [2, 3] {
        let msg = m.read().await;
        assert_eq!(msg["id"], id);
        assert_eq!(msg["error"]["code"], -32602);
    }
    m.send(json!({"hidden-marker":"private"})).await;
    assert_eq!(m.read().await["method"], "notifications/message");
    let oversized = vec![b'x'; DEFAULT_MAX_LINE_LENGTH + 1];
    timeout(LIMIT, m.child.stdin.as_mut().unwrap().write_all(&oversized))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(m.read().await["method"], "notifications/message");
    m.child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"\n")
        .await
        .unwrap();
    m.send(json!({"jsonrpc":"2.0","id":4,"method":"ping"}))
        .await;
    assert_eq!(m.read().await["result"], json!({}));
    let out = finish(m.child, 0).await;
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("Invalid MCP JSON-RPC envelope")
            && stderr.contains("MCP input frame exceeds")
    );
    assert!(!stderr.contains("hidden-marker"));
}

#[tokio::test]
async fn unkeyed_status_restores_late_admission_without_weakening_unknown_rows() {
    let p = Profile::new().await;
    p.reserve();
    for expected in ["unknown", "pending"] {
        if expected == "pending" {
            p.store()
                .open_ledger()
                .unwrap()
                .execute("UPDATE intents SET created_at=1", [])
                .unwrap();
            assert_eq!(
                p.store()
                    .mark_absent("K", &p.endpoint, ADDR, 1., None)
                    .unwrap()
                    .unwrap(),
                "absent"
            );
        }
        let child = p.start(&["--json", "intent", "status", ADDR]);
        p.intents(json!([row("jwt_pass")])).await;
        result(child, 0).await;
        assert_eq!(p.status("K"), expected);
        assert!(
            p.store()
                .check_open_pending(&p.endpoint, ADDR, false)
                .is_err()
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn trade_wait_keeps_key_across_progress_and_broken_output_pipes() {
    for broken in ["stdout", "stderr", "neither"] {
        let p = Profile::new().await;
        p.save(ADDR, "fixture-token");
        let mut args = OPEN.to_vec();
        if broken != "stdout" {
            args[0] = "--text";
        }
        args.push("--wait");
        let mut child = p.start(&args);
        match broken {
            "stdout" => drop(child.stdout.take()),
            "stderr" => drop(child.stderr.take()),
            _ => {}
        }
        let r = p.submission().await;
        let key = r.body["variables"]["input"]["intentKey"]
            .as_str()
            .unwrap()
            .to_owned();
        r.reply(accepted(&key, &json!("OPEN_TRADE"))).await;
        let poll = p.request().await;
        if broken == "neither" {
            let mut progress = String::new();
            timeout(
                LIMIT,
                BufReader::new(child.stderr.as_mut().unwrap()).read_line(&mut progress),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(progress.contains(&format!("Waiting for intent {key}")));
        }
        let mut item = row("exec_pass");
        item["intentKey"] = json!(key);
        item["body"]["orderType"] = json!("limit");
        item["txHash"] = Value::Null;
        poll.reply(json!({"data":{"userIntents":[item]}})).await;
        let doc = if broken == "stdout" {
            let out = finish(child, 1).await;
            let doc: Value = serde_json::from_slice(&out.stderr).unwrap();
            assert_eq!(doc["outcome"], "terminal");
            assert_eq!(doc["receipt"], Value::Null);
            assert_eq!(doc["interrupted"], false);
            doc
        } else {
            let doc = result(child, 0).await;
            assert_eq!(doc["outcome"], "placed");
            assert_eq!(doc["receipt"]["orderId"], Value::Null);
            doc
        };
        assert_eq!(doc["intentKey"], key);
        assert_eq!(p.status(&key), "terminal");
    }
}

#[tokio::test]
async fn mcp_rejects_overflow_but_admits_cancellation() {
    let p = Profile::new().await;
    let mut m = Mcp::start(&p).await;
    m.call(2, "market_read", json!({})).await;
    let held = p.request().await;
    for id in 3..66 {
        m.call(id, "market_read", json!({})).await;
    }
    m.send(json!({"jsonrpc":"2.0","method":"ping","id":66}))
        .await;
    let msg = m.read().await;
    assert_eq!(msg["id"], 66);
    assert_eq!(msg["error"]["code"], -32000);
    m.send(json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2}}))
        .await;
    let msg = m.read().await;
    assert_eq!(msg["id"], 2);
    assert_eq!(
        msg["error"],
        json!({"code":0,"message":"Request cancelled"})
    );
    m.child.kill().await.unwrap();
    drop(held);
}

#[tokio::test]
async fn unverified_close_and_partial_close_withhold_confirmation() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let mut m = Mcp::start(&p).await;
    for (id, name, op, pointer) in [
        (
            2,
            "mcp-trade-close-confirmation",
            "get_exchange_rate",
            "/data/base_last_update_time",
        ),
        (
            3,
            "trade-partial-close-mcp-changed-leverage",
            "is_after_hours_market",
            "/data",
        ),
    ] {
        let mut case = fixture(name);
        change(&mut case, op, pointer, Value::Null);
        let request = &case["actions"][0]["mcp"][2]["request"]["params"];
        m.call(
            id,
            request["name"].as_str().unwrap(),
            request["arguments"].clone(),
        )
        .await;
        let doc = p.reads(&case, m.answer(id)).await;
        assert!(doc.get("previewDigest").is_none(), "{doc}");
        if id == 2 {
            assert_eq!(
                doc["estimates"]["execution"]["code"],
                "OraclePublicationTimeUnknown"
            );
        } else {
            assert_eq!(doc["quote"]["effectiveLeverage"], Value::Null, "{doc}");
        }
    }
    finish(m.child, 0).await;
}

#[tokio::test]
async fn trade_and_preview_omit_unconnected_address() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let mut m = Mcp::start(&p).await;
    for (i, tool) in [
        "trade_open",
        "trade_close",
        "trade_cancel",
        "trade_adjust",
        "preview",
    ]
    .iter()
    .enumerate()
    {
        let id = 2 + i as u32;
        m.call(id, tool, json!({"addr":"fixture-private-address"}))
            .await;
        let msg = m.read().await;
        assert_eq!(msg["id"], id);
        assert!(!msg.to_string().contains("fixture-private-address"));
        if tool.starts_with("trade_") {
            assert_eq!(
                msg["result"]["structuredContent"]["code"], "SESSION_UNAVAILABLE",
                "{msg}"
            );
        }
    }
    finish(m.child, 0).await;
}

#[cfg(unix)]
#[tokio::test]
async fn interrupted_symbol_lookup_never_reserves() {
    let p = Profile::new().await;
    p.save(ADDR, "fixture-token");
    let mut args = OPEN.to_vec();
    args[4] = "BTC";
    let child = p.start(&args);
    let held = p.request().await;
    assert!(held.query().contains("borrowings"));
    interrupt(&child);
    assert_eq!(result(child, 1).await["error"]["message"], "Aborted");
    assert!(
        p.store()
            .list_pending(&p.endpoint, ADDR)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn mcp_symbol_resolution_and_unmatched_market() {
    let p = Profile::new().await;
    let case = fixture("trade-open-market-symbol");
    let mut m = Mcp::start(&p).await;
    for (id, symbol) in [(2, "bTc"), (3, "ZZZZ")] {
        m.preview(id, "open", json!({"market_id":symbol,"side":"long","order_type":"market","amount":"20","leverage":"2","slippage":"1"})).await;
        let doc = p.reads(&case, m.answer(id)).await;
        if id == 2 {
            assert_eq!(
                doc["intent"]["body"]["market"]["marketIndex"], "MarketIndex(3)",
                "{doc}"
            );
        } else {
            assert_eq!(doc["code"], "INVALID_REQUEST", "{doc}");
        }
    }
    finish(m.child, 0).await;
}

#[tokio::test]
async fn dry_run_with_wait_never_polls_or_creates_a_ledger() {
    for format in ["--json", "--text"] {
        let p = Profile::new().await;
        p.save(ADDR, "fixture-token");
        let mut args = OPEN.to_vec();
        args[0] = format;
        args.extend(["--dry-run", "--wait"]);
        let out = p
            .reads(
                &fixture("mcp-trade-open-confirmation"),
                finish(p.start(&args), 0),
            )
            .await;
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(
            text.contains("OPEN_TRADE") && !text.contains("fixture-token"),
            "{text}"
        );
        assert!(!p.home.path().join("trader/intents.sqlite3").exists());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_closed_stdout_exits_even_with_open_stdin() {
    let p = Profile::new().await;
    let mut m = Mcp::start(&p).await;
    drop(m.lines);
    m.child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n")
        .await
        .unwrap();
    let _input = m.child.stdin.take().unwrap();
    timeout(LIMIT, m.child.wait()).await.unwrap().unwrap();
}

#[path = "trade_flow/pinned_account.rs"]
mod pinned_account;
#[path = "trade_flow/reconciliation.rs"]
mod reconciliation;
