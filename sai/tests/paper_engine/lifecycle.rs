use std::{cell::Cell, fs, process::Output, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::Command,
    sync::watch,
    time::{sleep, timeout},
};

use sai_core::paper::engine::read_status;

use super::{PaperPaths, TapeWrite, keeper, sai};

#[tokio::test]
async fn paper_binary_trades_and_reports_from_a_recorded_tape() {
    let home = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    // First nine rows of `sai paper tape record BTC` on 2026-12-10 UTC.
    let tape: Vec<TapeWrite> = include_str!("../fixtures/paper-btc-tape.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_url = format!("http://{}", http.local_addr().unwrap());
    let ws_url = format!("ws://{}", ws.local_addr().unwrap());
    let (height, chain) = watch::channel((tape[0].block, "cataclysm-1"));
    let live_execution = Cell::new(true);
    let command = |args: &[&str]| {
        let mut cmd = Command::from(sai(home.path()));
        cmd.env("NO_PROXY", "127.0.0.1")
            .env("SAI_LCD_ENDPOINT", &http_url)
            .args(["--endpoint", &http_url, "--ws-endpoint", &ws_url])
            .args(["--as", "local", "paper", "--json"])
            .args(args)
            .kill_on_drop(true);
        cmd
    };
    let run = |args: &[&str]| {
        let mut cmd = command(args);
        async move { success(cmd.output().await.unwrap()) }
    };

    timeout(Duration::from_secs(15), async {
        tokio::select! {
            () = serve_http(&http, &tape[0], chain, &live_execution) => unreachable!(),
            () = async {
                let init = run(&["init"]).await;
                let run_id = &init["runId"];
                assert_eq!(init["capitalUsd"], 10000.0);
                let mut engine = command(&["engine", "run"]).spawn().unwrap();
                let mut socket = keeper::subscribe(crate::loopback::accept_async(&ws).await).await;
                let feed = async |index: usize, socket: &mut _| {
                    let write = &tape[index];
                    height.send_replace((write.block, "cataclysm-1"));
                    keeper::publish(socket, keeper::payload(std::slice::from_ref(write))).await;
                    // The engine publishes this block while holding the journal lock.
                    // The next CLI journal read waits for the associated fills.
                    while read_status(&paths)
                        .unwrap()
                        .and_then(|status| status.last_write_block) != Some(write.block)
                    {
                        sleep(Duration::from_millis(10)).await;
                    }
                };
                feed(0, &mut socket).await;

                // An invalid archived day makes any accidental scan fail the open.
                let archive = paths.prices.join("2000-01-01.jsonl");
                fs::write(&archive, "invalid archived tape\n").unwrap();
                let market = run(&[
                    "trade", "open", "--market", "BTC", "--side", "long", "--type", "market",
                    "--amount", "100", "--leverage", "2", "--slippage", "1",
                ]).await;
                assert_eq!(market["status"], "accepted");
                assert_eq!(market["runId"], *run_id);
                feed(1, &mut socket).await;
                assert_eq!(run(&["fills"]).await["fills"], json!([]));
                let limit = run(&[
                    "trade", "open", "--market", "BTC", "--side", "short", "--type", "limit",
                    "--price", "47640", "--amount", "100", "--leverage", "2", "--slippage", "1",
                    "--reason", " =1+1",
                ]).await;
                assert_eq!(limit["status"], "accepted");
                // Keeper's HTTP snapshot stays on the first write. Admission uses the newer tape.
                assert_eq!(limit["referencePrice"], tape[1].price.to_string());
                fs::remove_file(archive).unwrap();
                feed(2, &mut socket).await;
                let fills = run(&["fills"]).await;
                let fills = fills["fills"].as_array().unwrap();
                assert_eq!(fills.len(), 1);
                assert_eq!(fills[0]["orderId"], market["intentKey"]);
                assert_eq!(fills[0]["block"], tape[2].block);
                assert_eq!(fills[0]["fillPrice"], tape[2].price);
                let long_id = fills[0]["positionId"].as_str().unwrap();

                feed(3, &mut socket).await;
                let fills = run(&["fills"]).await;
                let fills = fills["fills"].as_array().unwrap();
                assert_eq!(fills.len(), 2);
                let short = fills.iter().find(|fill| fill["orderId"] == limit["intentKey"]).unwrap();
                assert_eq!(short["block"], tape[3].block);
                assert_eq!(short["fillPrice"], 47640.0);
                let short_id = short["positionId"].as_str().unwrap();

                let rejected = command(&[
                    "trade", "margin", long_id, "--direction", "remove", "--amount", "1",
                    "--max-collateral-usd", "200",
                ]).output().await.unwrap();
                assert!(!rejected.status.success());
                let error: Value = serde_json::from_slice(&rejected.stdout).unwrap();
                assert_eq!(error["error"]["message"], "--max-collateral-usd requires --direction add");
                let tpsl = run(&[
                    "trade", "tpsl", long_id, "--take-profit", "48000", "--stop-loss", "47000", "--wait",
                ]).await;
                assert_eq!(tpsl["outcome"], "succeeded");
                assert_eq!(tpsl["receipt"]["positionNow"]["tp"], 48000.0);
                assert_eq!(tpsl["receipt"]["positionNow"]["sl"], 47000.0);

                live_execution.set(false);
                let partial = run(&[
                    "trade", "partial-close", long_id, "--percent", "25", "--lcd-endpoint", &http_url,
                ]).await;
                assert_eq!(partial["status"], "accepted");
                let partial_key = partial["intentKey"].as_str().unwrap();
                feed(4, &mut socket).await;
                feed(5, &mut socket).await;
                feed(6, &mut socket).await;
                let settled = run(&["intent", "wait", partial_key, "--addr", "local", "--timeout", "1"]).await;
                assert_eq!(settled["receipt"]["execution"]["block"], tape[6].block);
                assert_eq!(settled["receipt"]["positionNow"]["collateralAmount"], 74_925_000);

                height.send_replace((tape[6].block, "other-chain"));
                let rejected = command(&["trade", "close", long_id]).output().await.unwrap();
                assert!(!rejected.status.success());
                let error: Value = serde_json::from_slice(&rejected.stdout).unwrap();
                assert_eq!(error["error"]["message"], "Keeper trading route and LCD network do not match");
                height.send_replace((tape[6].block, "cataclysm-1"));
                assert_eq!(run(&["trade", "close", long_id]).await["status"], "accepted");
                assert_eq!(run(&["trade", "close", short_id]).await["status"], "accepted");
                feed(7, &mut socket).await;
                feed(8, &mut socket).await;

                let pnl = run(&["pnl"]).await;
                assert_eq!(pnl["runId"], *run_id);
                assert_eq!(pnl["unrealizedPnlUsd"], 0.0);
                let fees = pnl["feesUsd"].as_f64().unwrap();
                let realized = pnl["realizedPnlUsd"].as_f64().unwrap();
                let equity = pnl["equityUsd"].as_f64().unwrap();
                assert!((fees - 0.41978).abs() < 1e-8, "{pnl:#}");
                assert!((realized - (-0.03295150393098318)).abs() < 1e-8, "{pnl:#}");
                assert!((equity - (10000.0 + realized - fees)).abs() < 1e-8);
                let stats = run(&["stats"]).await;
                assert_eq!(stats["fills"], 2);
                assert_eq!(stats["closedPositions"], 2);
                let verify = run(&["verify"]).await;
                assert_eq!(verify["ok"], true, "{verify:#}");

                let jsonl = run(&["export"]).await;
                assert_eq!(jsonl["files"][1]["rows"], 2);
                assert_eq!(jsonl["files"][2]["rows"], 3);
                let journal = fs::read_to_string(jsonl["files"][0]["path"].as_str().unwrap()).unwrap();
                assert!(journal.contains(r#""reason":" =1+1""#));
                let csv = run(&["export", "--format", "csv"]).await;
                let journal = fs::read_to_string(csv["files"][0]["path"].as_str().unwrap()).unwrap();
                assert!(journal.contains(",' =1+1,"));

                assert_eq!(run(&["engine", "stop"]).await["running"], false);
                assert!(engine.wait().await.unwrap().success());
            } => {}
        }
    }).await.unwrap();
}

fn success(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["mode"], "paper");
    assert_eq!(value["account"], "local");
    value
}

async fn serve_http(
    listener: &TcpListener,
    first: &TapeWrite,
    header: watch::Receiver<(u64, &str)>,
    live_execution: &Cell<bool>,
) {
    let mut markets: Value = serde_json::from_str(include_str!(
        "../../src/paper/trade/fixtures/btc-keeper-snapshot.json"
    ))
    .unwrap();
    let market = &mut markets["markets"]["perp"]["borrowings"][0];
    market["triggerOrderFeePct"] = json!(0.0001);
    let markets = markets["markets"].take();
    let prices = keeper::payload(std::slice::from_ref(first));
    loop {
        let stream = crate::loopback::accept_async(listener).await;
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        let request = line.clone();
        let mut content_length = 0;
        loop {
            line.clear();
            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; content_length];
        stream.read_exact(&mut body).await.unwrap();
        let response = if request.starts_with("POST ") {
            let body: Value = serde_json::from_slice(&body).unwrap();
            let query = body["query"].as_str().unwrap();
            let data = if query.contains("borrowings") {
                markets.clone()
            } else if query.contains("tokenPricesUsd") {
                json!({"oracle": prices["data"]})
            } else if query.contains("oneClickTrading") {
                json!({"oneClickTrading": {
                    "enabled": live_execution.get(),
                    "chainId": "cataclysm-1",
                    "contractAddress": live_execution.get().then_some("nibi1paper"),
                }})
            } else {
                panic!("unexpected Keeper query {query}");
            };
            json!({"data": data})
        } else if request.contains("/node_info ") {
            json!({"default_node_info": {"network": "cataclysm-1"}})
        } else if request.contains("/blocks/latest?") {
            let (height, chain_id) = *header.borrow();
            json!({"block": {"header": {"chain_id": chain_id, "height": height.to_string()}}})
        } else {
            let encoded = request
                .split_whitespace()
                .nth(1)
                .unwrap()
                .rsplit('/')
                .next()
                .unwrap();
            let encoded = percent_decode_str(encoded).collect::<Vec<_>>();
            let query: Value = serde_json::from_slice(&STANDARD.decode(encoded).unwrap()).unwrap();
            let key = query.as_object().unwrap().keys().next().unwrap();
            let data = match key.as_str() {
                "get_market" => {
                    json!({"group_index": "GroupIndex(0)", "fee_index": "FeeIndex(0)"})
                }
                "get_group" => {
                    json!({"min_leverage": "1", "max_leverage": "100"})
                }
                "get_pair_custom_max_leverage" => json!("0"),
                "get_fees" => json!({
                    "min_position_size_usd": "1000000", "open_fee_p": "0.0005",
                    "close_fee_p": "0.0005", "trigger_order_fee_p": "0.0001",
                }),
                _ => panic!("unexpected LCD query {query}"),
            };
            json!({"data": data})
        };
        let response = response.to_string();
        stream.write_all(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        ).as_bytes()).await.unwrap();
    }
}
