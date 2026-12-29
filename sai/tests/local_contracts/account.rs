use super::*;
use chrono::{TimeDelta, Utc};
use futures_util::{SinkExt, StreamExt};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{Request, Response},
    },
};

const USER: &str = "0x1111111111111111111111111111111111111111";

// Change the data behind the recorded requests without changing the recorded snapshots.
struct Market {
    http: Vec<Value>,
    payload: Value,
}

impl Market {
    fn new() -> Self {
        let case: Value = serde_json::from_str(include_str!(
            "../golden/account-overview-liquidation-json.json"
        ))
        .unwrap();
        let mut http = case["http"].as_array().unwrap().clone();
        let block = Utc::now() - TimeDelta::seconds(3);
        for entry in &mut http {
            let mut raw = entry["response"]
                .as_str()
                .unwrap()
                .replace("<RISK-TIME>", &block.to_rfc3339());
            for offset in [0, -3] {
                let mark = block.timestamp() - 10 + offset;
                raw = raw
                    .replace(&format!("<MARK-SECONDS:{offset}>"), &mark.to_string())
                    .replace(
                        &format!("<MARK-MILLIS:{offset}>"),
                        &(mark * 1000).to_string(),
                    );
            }
            entry["response"] = serde_json::from_str(&raw).unwrap();
        }
        let message: Value =
            serde_json::from_str(case["ws"][0]["steps"][3]["send"].as_str().unwrap()).unwrap();
        Self {
            http,
            payload: message["payload"].clone(),
        }
    }

    async fn serve(&self, listener: TcpListener) {
        let stream = crate::loopback::accept_async(&listener).await;
        let mut ws = subscribe(stream).await;
        ws.send(Message::text(
            json!({"id":"1","type":"next","payload":self.payload}).to_string(),
        ))
        .await
        .unwrap();
        drop(ws);
        loop {
            let stream = crate::loopback::accept_async(&listener).await;
            self.reply(stream).await;
        }
    }

    async fn reply(&self, stream: TcpStream) {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let path = line
            .split_whitespace()
            .nth(1)
            .unwrap()
            .split('?')
            .next()
            .unwrap();
        let mut len = 0;
        loop {
            let mut header = String::new();
            assert!(reader.read_line(&mut header).await.unwrap() > 0);
            if header == "\r\n" {
                break;
            }
            if let Some(n) = header.to_lowercase().strip_prefix("content-length:") {
                len = n.trim().parse().unwrap();
            }
        }
        let mut data = vec![0; len];
        reader.read_exact(&mut data).await.unwrap();
        let request = if len == 0 {
            Value::Null
        } else {
            serde_json::from_slice(&data).unwrap()
        };
        let response = if let Some(height) = path
            .strip_prefix("/cosmos/base/tendermint/v1beta1/blocks/")
            .filter(|x| *x != "latest")
        {
            json!({"block":{"header":{"height":height,"chain_id":"cataclysm-1","time":"2020-01-01T00:00:00Z"}}})
        } else {
            let entry = self
                .http
                .iter()
                .find(|e| {
                    e["path"]
                        .as_str()
                        .unwrap()
                        .trim_start_matches("<SCOPE>")
                        .split('?')
                        .next()
                        == Some(path)
                        && e["request"] == request
                })
                .unwrap_or_else(|| panic!("unexpected {path} {request}"));
            entry["response"].clone()
        };
        let body = response.to_string();
        let reply = format!(
            "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\ngrpc-metadata-x-cosmos-block-height: 50407230\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        reader
            .into_inner()
            .write_all(reply.as_bytes())
            .await
            .unwrap();
    }

    async fn run(&self, command: &[&str]) -> Value {
        let home = tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        if command[0] == "overview" {
            use sai_core::storage::{IntentStatus, Storage};
            let storage = Storage::new(home.path());
            let endpoint = format!("http://{addr}/query");
            storage
                .pending(KEY, &endpoint, USER, "OPEN_TRADE", "")
                .unwrap();
            storage
                .set_status(KEY, &endpoint, USER, IntentStatus::Pending)
                .unwrap();
        }
        let mut cmd = tokio::process::Command::from(sai(home.path()));
        cmd.kill_on_drop(true)
            .env("SAI_ENDPOINT", format!("http://{addr}/query"))
            .env("SAI_WS_ENDPOINT", format!("ws://{addr}/query"))
            .env("SAI_LCD_ENDPOINT", format!("http://{addr}"))
            .args(["--json", "account"])
            .args(command);
        tokio::select! {
        _=self.serve(listener)=>unreachable!(),
        result=cmd.output()=>{let out=result.unwrap();assert!(out.status.success(),"{out:?}");serde_json::from_slice(&out.stdout).unwrap()},
        _=tokio::time::sleep(std::time::Duration::from_secs(4))=>panic!("account read stalled")
        }
    }

    async fn overview(&self) -> Value {
        self.run(&["overview", "--as", USER]).await
    }
}

#[tokio::test]
async fn balance_stream() {
    let mut market = Market::new();
    let rows = &mut market.payload["data"]["userBalances"];
    rows[2]["usd_value"] = json!(99999);
    rows[3]["amount"] = Value::Null;
    let report = market.run(&["balances", USER]).await;
    let balances = &report["data"]["userBalances"];
    assert_eq!(balances[2]["usd_value"], 22.091064);
    assert_eq!(balances[2]["stale"], true);
    assert_eq!(balances[3]["usd_value"], Value::Null);
    assert_eq!(balances[4]["stale"], false);
    assert_eq!(balances[4]["usd_value"], 12.125);
}

#[tokio::test]
async fn overview_partial_rows() {
    let mut market = Market::new();
    market.payload["data"]["userBalances"] = json!([]);
    market.http[16]["response"]["data"]["perp"]["marketOrders"]
        .as_array_mut()
        .unwrap()
        .push(json!({"sequence":401,"side":"invalid"}));
    let report = market.overview().await;
    let balances = &report["balances"];
    assert_eq!(balances["error"]["code"], "INCOMPLETE_DATA");
    assert!(balances["data"]["balance"]["usd"].is_null());
    let blocker = &report["blockingIntents"]["data"][0];
    assert_eq!(blocker["status"], "pending");
    assert_eq!(blocker["scope"], "allTrades");
    let queued = &report["queuedMarketOrders"];
    assert_eq!(queued["data"][0]["sequence"], 400);
    assert_eq!(queued["error"]["code"], "INCOMPLETE_DATA");
    assert_eq!(
        report["positions"]["data"]["items"][0]["riskStatus"],
        "verified"
    );
}

#[tokio::test]
async fn overview_oracle_boundary() {
    let mut market = Market::new();
    market.http[11]["response"]["data"]["stale_price_expiration_secs"] = json!(10);
    let report = market.overview().await;
    let items = &report["positions"]["data"]["items"];
    assert_eq!(items[0]["riskStatus"], "verified", "{items}");
    assert_eq!(items[0]["unrealizedPnlUsd"], 0.48);
    assert_eq!(report["balances"]["data"]["balance"]["stale"], true);
    market.http[11]["response"]["data"]["stale_price_expiration_secs"] = json!(9);
    let report = market.overview().await;
    let stale = &report["positions"]["data"]["items"][0];
    assert_eq!(stale["riskReason"], "Contract oracle mark is stale");
    assert!(stale["unrealizedPnlUsd"].is_null());
    assert!(
        stale["liquidationWarning"]
            .as_str()
            .unwrap()
            .contains("stale")
    );
}

#[tokio::test]
async fn overview_after_hours() {
    let mut market = Market::new();
    market.http[7]["response"]["data"]["needs_after_hours_trigger"] = json!(true);
    market.http[7]["response"]["data"]["liquidation_price"] = json!("101");
    let report = market.overview().await;
    let row = &report["positions"]["data"]["items"][0];
    assert_eq!(row["afterHoursLeverageAdjustmentPending"], true);
    assert!(row["liquidationDistancePercent"].as_f64().unwrap() < 0.);
    for key in [
        "unrealizedPnlUsd",
        "unrealizedPnlPercent",
        "takeProfitDistancePercent",
        "stopLossDistancePercent",
    ] {
        assert!(row[key].is_null());
    }
}

#[tokio::test]
async fn overview_pnl_caps() {
    let mut market = Market::new();
    market.http[2]["response"]["data"]["oracle"]["tokenPricesUsd"] = json!([]);
    market.http[0]["response"]["data"]["perp"]["trades"][1]["leverage"] = json!(20);
    market.http[13]["response"]["data"]["trade"]["leverage"] = json!("20");
    for (price, percent, usd) in [("100", -100., -10.), ("0.01", 900., 90.)] {
        market.http[15]["response"]["data"]["rate"]["base_per_quote"] = json!(price);
        let report = market.overview().await;
        let row = &report["positions"]["data"]["items"][1];
        assert_eq!(row["collateralUsd"], 10.);
        assert_eq!(row["unrealizedPnlPercent"], percent);
        assert_eq!(row["unrealizedPnlUsd"], usd);
    }
}

#[tokio::test]
async fn overview_unconfirmed_risk() {
    for (entry, field, value) in [(7, "trade", json!("10")), (10, "rate", Value::Null)] {
        let mut market = Market::new();
        let key = if entry == 7 {
            "leverage"
        } else {
            "base_last_update_time"
        };
        market.http[entry]["response"]["data"][field][key] = value;
        let report = market.overview().await;
        let data = &report["positions"]["data"];
        let row = &data["items"][0];
        assert_ne!(row["riskStatus"], "verified");
        assert_eq!(row["id"], 0);
        assert!(row["liquidationDistancePercent"].is_null());
        assert!(row["unrealizedPnlUsd"].is_null() && data["unrealizedPnlUsd"].is_null());
    }
}

#[tokio::test]
async fn overview_chain_mismatch() {
    let mut market = Market::new();
    market.http[4]["response"]["block"]["header"]["chain_id"] = json!("other-chain");
    let report = market.overview().await;
    let balance = &report["balances"]["data"]["balance"];
    assert_eq!(balance["usd"], 150.813685);
    assert!(balance["sourceAgeSeconds"].is_null());
    assert!(balance["stale"].is_null());
    assert!(report["positions"]["data"]["unrealizedPnlUsd"].is_null());
}

#[tokio::test]
async fn overview_malformed_position() {
    let mut market = Market::new();
    market.http[0]["response"]["data"]["perp"]["trades"][0]["isLong"] = json!("yes");
    let report = market.overview().await;
    assert_eq!(report["positions"]["error"]["code"], "INCOMPLETE_DATA");
    assert_eq!(report["balances"]["data"]["credits"]["usd"], 22.091064);
    assert_eq!(report["queuedMarketOrders"]["data"][0]["sequence"], 400);
}

#[tokio::test]
async fn doctor_reconcile() {
    use sai_core::storage::{Session, Storage};
    let home = tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/query", listener.local_addr().unwrap());
    let storage = Storage::new(home.path());
    storage
        .save_session(Session::new(
            MARKER.to_owned().into(),
            USER.into(),
            "2099-01-01T00:00:00Z".into(),
            endpoint.clone(),
        ))
        .unwrap();
    storage
        .pending(KEY, &endpoint, USER, "CLOSE_POSITION", "7")
        .unwrap();
    let mut market = Market::new();
    market.http[1]["request"]["variables"]["key"] = json!(KEY);
    market.http[1]["response"]["data"]["userIntents"] = json!([{"intentKey":KEY,"evmAddress":USER,"execActor":"server","lifecycleStep":"exec_fail"}]);
    market.http[3]["response"]["data"]["oneClickTrading"]["enabled"] = json!(false);
    let server = async {
        let stream = crate::loopback::accept_async(&listener).await;
        let db = storage.open_ledger().unwrap();
        db.execute("INSERT INTO intents(id,endpoint,account,kind,status,entity) VALUES('new',?,?,'CLOSE_POSITION','unknown','8')",[&endpoint,USER]).unwrap();
        drop(db);
        market.reply(stream).await;
        let stream = crate::loopback::accept_async(&listener).await;
        market.reply(stream).await;
    };
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = socket.local_addr().unwrap();
    let mut command = tokio::process::Command::from(sai(home.path()));
    command
        .kill_on_drop(true)
        .env("SAI_ENDPOINT", &endpoint)
        .env("SAI_WS_ENDPOINT", format!("ws://{addr}"))
        .env("SAI_LCD_ENDPOINT", format!("http://{addr}"))
        .args(["--json", "doctor"]);
    let (_, result) = tokio::time::timeout(std::time::Duration::from_secs(4), async {
        tokio::join!(server, command.output())
    })
    .await
    .unwrap();
    let result = result.unwrap();
    assert_eq!(result.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert!(!report.to_string().contains(MARKER));
    let checks = report["error"]["details"]["checks"].as_array().unwrap();
    let check = |name: &str| checks.iter().find(|c| c["id"] == name).unwrap();
    assert_eq!(check("keeper")["status"], "warn");
    assert_eq!(check("intents")["details"]["blocking"], json!(["new"]));
    assert_eq!(
        check("intents")["changes"],
        json!([format!("reconciled intent {KEY} with Keeper")])
    );
}

#[tokio::test]
async fn overview_quote_units() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut market = Market::new();
    market.http[0]["response"]["data"]["perp"]["trades"][0]["perpBorrowing"]["quoteToken"] =
        json!({"id":17,"symbol":"QUOTE"});
    market.http[8]["response"]["data"]["quote"] = json!("TokenIndex(17)");
    market.http[7]["response"]["data"]["liquidation_price"] = json!("90");
    let key = STANDARD
        .encode(br#"{"get_exchange_rate_stamped":{"base":3,"quote":17}}"#)
        .replace('=', "%3D");
    market.http[10]["path"] = json!(format!(
        "<SCOPE>/cosmwasm/wasm/v1/contract/nibi1oraclefixture/smart/{key}"
    ));
    market.http[10]["response"]["data"]["rate"]["quote_price_usd"] = json!("2");
    let report = market.overview().await;
    let row = &report["positions"]["data"]["items"][0];
    assert_eq!(row["markPriceUsd"], 200.);
    assert_eq!(row["liquidationPriceUsd"], 180.);
    assert_eq!(row["liquidationDistancePercent"], 10.);
    assert_eq!(row["takeProfitPriceUsd"], 225.);
    assert_eq!(row["takeProfitDistancePercent"], 12.5);
    let source = &row["markSource"];
    assert!(
        source["quote"]["sourceAgeSeconds"].as_f64().unwrap()
            > source["base"]["sourceAgeSeconds"].as_f64().unwrap()
    );
}

#[tokio::test]
async fn overview_stale_membership() {
    let mut market = Market::new();
    market.http[4]["response"]["block"]["header"]["time"] =
        json!((Utc::now() - TimeDelta::minutes(2)).to_rfc3339());
    let report = market.overview().await;
    let positions = &report["positions"];
    assert_eq!(positions["membership"]["status"], "stale");
    assert_eq!(positions["data"]["items"].as_array().unwrap().len(), 2);
    assert!(positions["data"]["unrealizedPnlUsd"].is_null());
}

#[tokio::test]
async fn overview_failed_sections() {
    let mut market = Market::new();
    market.payload = json!({"errors":[{"message":MARKER}]});
    market.http[1]["response"] = json!({"errors":[{"message":MARKER}]});
    market.http[8]["response"] = Value::Null;
    let report = market.overview().await;
    assert!(!report.to_string().contains(MARKER));
    assert_eq!(report["balances"]["error"]["code"], "STREAM_ERROR");
    assert_eq!(report["positions"]["error"]["code"], "INCOMPLETE_DATA");
    assert!(report["positions"]["data"]["unrealizedPnlUsd"].is_null());
    assert_eq!(
        report["positions"]["data"]["items"][1]["riskStatus"],
        "verified"
    );
}

// Tungstenite fixes the error type of its handshake callback.
#[allow(clippy::result_large_err)]
async fn subscribe(stream: TcpStream) -> tokio_tungstenite::WebSocketStream<TcpStream> {
    let mut ws = accept_hdr_async(stream, |_: &Request, mut r: Response| {
        r.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            "graphql-transport-ws".parse().unwrap(),
        );
        Ok(r)
    })
    .await
    .unwrap();
    let init = ws.next().await.unwrap().unwrap();
    assert!(init.to_text().unwrap().contains("connection_init"));
    for (message, expected) in [("connection_ack", "subscribe"), ("ping", "pong")] {
        ws.send(Message::text(json!({"type":message}).to_string()))
            .await
            .unwrap();
        let frame = ws.next().await.unwrap().unwrap();
        let request: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
        assert_eq!(request["type"], expected);
        if expected == "subscribe" {
            assert_eq!(request["payload"]["variables"]["user"], USER);
        }
    }

    ws
}

#[tokio::test]
async fn balance_stream_errors() {
    use sai_core::keeper::stream::{Subscription, snapshot};
    for message in [
        json!({"type":"complete","id":"1"}).to_string(),
        json!({"type":"next","id":"1","payload":{"data":{"userBalances":null}}}).to_string(),
        MARKER.to_string(),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/query", listener.local_addr().unwrap());
        let server = async {
            let mut ws = subscribe(crate::loopback::accept_async(&listener).await).await;
            ws.send(Message::text(message)).await.unwrap();
        };
        let subscription = Subscription::Balances(USER.into());
        let read = snapshot(&url, &subscription, || {}, std::future::pending());
        let (_, result) = tokio::time::timeout(std::time::Duration::from_secs(4), async {
            tokio::join!(server, read)
        })
        .await
        .unwrap();
        let err = result.unwrap_err();
        assert_eq!(err.code, sai_core::errors::Code::StreamError);
        assert!(!err.message.contains(MARKER));
    }
}

#[tokio::test]
async fn overview_missing_collateral_time() {
    let mut market = Market::new();
    market.http[12]["response"]["data"]["rate"]["base_last_update_time"] = Value::Null;
    let report = market.overview().await;
    let positions = &report["positions"];
    assert_eq!(positions["membership"]["status"], "verified");
    let row = &positions["data"]["items"][0];
    assert_eq!(row["riskStatus"], "partial");
    assert_eq!(
        row["riskReason"],
        "Collateral oracle publish time is unknown"
    );
    assert_eq!(row["markPriceUsd"], 100.);
    assert_eq!(row.get("unrealizedPnlUsd"), Some(&Value::Null));
    assert_eq!(
        positions["data"].get("unrealizedPnlUsd"),
        Some(&Value::Null)
    );
}

fn local_reads(home: &Path, listener: &TcpListener) -> tokio::process::Command {
    let addr = listener.local_addr().unwrap();
    let mut command = tokio::process::Command::from(sai(home));
    command
        .kill_on_drop(true)
        .env("SAI_LOG", "1")
        .env("SAI_ENDPOINT", format!("http://{addr}/query"))
        .env("SAI_WS_ENDPOINT", format!("ws://{addr}/query"))
        .env("SAI_LCD_ENDPOINT", format!("http://{addr}"));
    command
}

#[tokio::test]
async fn invalid_addresses_stop_before_keeper() {
    let home = tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://example.invalid/path?key={MARKER}");
    let checks = async {
        for args in [
            vec!["account", "overview", "--as", &url],
            vec!["--as", &url, "account", "overview"],
            vec!["account", "overview", "--as", ""],
            vec!["--as", "", "account", "overview"],
            vec!["account", "positions", &url],
            vec!["account", "balances", &url],
            vec!["account", "history", &url],
            vec!["intent", "local", &url],
            vec!["intent", "status", &url],
            vec!["watch", "positions", &url],
            vec!["watch", "balances", &url],
        ] {
            let result = local_reads(home.path(), &listener)
                .arg("--json")
                .args(&args)
                .output()
                .await
                .unwrap();
            assert_eq!(result.status.code(), Some(2), "{args:?} {result:?}");
            let bytes = [result.stdout, result.stderr].concat();
            assert!(!String::from_utf8_lossy(&bytes).contains(MARKER));
            let error: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(error["error"]["code"], "INVALID_REQUEST");
        }
    };
    tokio::select! {
    biased;
    _=crate::loopback::accept_async(&listener)=>panic!("invalid address reached Keeper"),
    _=checks=>{},
    _=tokio::time::sleep(std::time::Duration::from_secs(4))=>panic!("invalid input blocked")
    }
    assert!(!json!(logs::read(home.path())).to_string().contains(MARKER));
}

#[tokio::test]
async fn mcp_rejects_invalid_read_addresses() {
    use std::process::Stdio;
    let home = tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    use sai_core::storage::{Session, Storage};
    Storage::new(home.path())
        .save_session(Session::new(
            "synthetic-session".to_owned().into(),
            format!("https://example.invalid/{MARKER}"),
            "2099-01-01T00:00:00Z".into(),
            format!("http://{}/query", listener.local_addr().unwrap()),
        ))
        .unwrap();
    let mut child = local_reads(home.path(), &listener)
        .args(["mcp", "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    let checks = async {
        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"read-test","version":"1"}}});
        input
            .write_all(format!("{init}\n").as_bytes())
            .await
            .unwrap();
        assert!(
            output
                .next_line()
                .await
                .unwrap()
                .unwrap()
                .contains("protocolVersion")
        );
        input
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .unwrap();
        let mut id = 1;
        let url = format!("https://example.invalid/?key={MARKER}");
        for name in [
            "account_overview",
            "account_positions",
            "account_balances",
            "account_history",
            "intent_local",
            "intent_status",
        ] {
            // An empty address means the active account, except for the overview.
            let empty = match name {
                "account_overview" => "INVALID_REQUEST",
                _ => "SESSION_UNAVAILABLE",
            };
            for (addr, expected) in [
                (json!(""), empty),
                (json!(url), "INVALID_REQUEST"),
                (Value::Null, "SESSION_UNAVAILABLE"),
            ] {
                id += 1;
                let request = json!({"jsonrpc":"2.0","method":"tools/call","id":id,"params":{"name":name,"arguments":{"addr":addr}}});
                input
                    .write_all(format!("{request}\n").as_bytes())
                    .await
                    .unwrap();
                let line = output.next_line().await.unwrap().unwrap();
                assert!(!line.contains(MARKER));
                let reply: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(reply["id"], id);
                assert_eq!(
                    reply["result"]["structuredContent"]["code"], expected,
                    "{name} {line}"
                );
            }
        }
        drop(input);
        assert!(child.wait().await.unwrap().success());
    };
    tokio::select! {
    biased;
    _=crate::loopback::accept_async(&listener)=>panic!("invalid address reached Keeper"),
    _=checks=>{},
    _=tokio::time::sleep(std::time::Duration::from_secs(4))=>panic!("MCP stalled")
    }
    assert!(!json!(logs::read(home.path())).to_string().contains(MARKER));
}

#[test]
fn intent_local_accepts_nibiru_and_evm_addresses() {
    let home = tempdir().unwrap();
    for addr in [USER, "nibi1hwamhwamhwamhwamhwamhwamhwamhwamc9gs8a"] {
        assert_eq!(cli(home.path(), &["intent", "local", addr]), json!([]));
    }
}
