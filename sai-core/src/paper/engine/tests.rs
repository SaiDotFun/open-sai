use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{Request, Response},
    },
};

use super::*;

const ORACLE_WRITES: &str = include_str!("oracle.jsonl");
const LATER_BTC: &str = r#"{"token":3,"symbol":"BTC","price":48015.465,"block":51882516,"blockTs":"2026-12-10T08:45:50.573972Z","seenAt":"2026-12-10T08:45:53Z"}"#;

async fn send_markets(mut stream: TcpStream) {
    let mut body = Vec::new();
    let mut chunk = [0; 4096];
    while !String::from_utf8_lossy(&body).contains("borrowings") {
        let len = stream.read(&mut chunk).await.unwrap();
        assert!(len > 0);
        body.extend_from_slice(&chunk[..len]);
    }
    let response = json!({"data":{"perp":{"borrowings":[
        {"marketId":0,"baseToken":{"id":3,"symbol":"BTC"},"collateralToken":{"symbol":"USDC"}},
        {"marketId":1,"baseToken":{"id":4,"symbol":"ETH"},"collateralToken":{"symbol":"USDC"}}
    ]}}});
    let response = response.to_string();
    stream.write_all(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
        response.len()
    ).as_bytes()).await.unwrap();
}

fn payload(writes: &[TapeWrite]) -> Value {
    let rows: Vec<_> = writes.iter().map(|write| json!({
        "token": {"id":write.token, "symbol":write.symbol},
        "priceUsd": write.price,
        "lastUpdatedBlock": {"block":write.block,"block_ts":write.block_ts}
    })).collect();
    json!({"data":{"tokenPricesUsd":rows}})
}

async fn send_snapshot(stream: TcpStream, snapshot: Value, disconnect: bool) {
    let mut ws =
        accept_hdr_async(stream, |request: &Request, mut response: Response| {
            assert_eq!(
                request.headers()["sec-websocket-protocol"],
                "graphql-transport-ws"
            );
            response.headers_mut().insert(
                "sec-websocket-protocol",
                "graphql-transport-ws".parse().unwrap(),
            );
            Ok(response)
        })
        .await
        .unwrap();
    let init = ws.next().await.unwrap().unwrap();
    let init: Value = serde_json::from_str(init.to_text().unwrap()).unwrap();
    assert_eq!(init["type"], "connection_init");
    ws.send(Message::text(r#"{"type":"connection_ack"}"#))
        .await
        .unwrap();
    let subscription = ws.next().await.unwrap().unwrap();
    let subscription: Value =
        serde_json::from_str(subscription.to_text().unwrap()).unwrap();
    assert_eq!(subscription["type"], "subscribe");
    assert!(
        subscription["payload"]["query"]
            .as_str()
            .unwrap()
            .contains("tokenPricesUsd")
    );
    ws.send(Message::text(
        json!({"id":"1","type":"next","payload":snapshot}).to_string(),
    ))
    .await
    .unwrap();
    if disconnect {
        ws.close(None).await.unwrap();
    } else {
        let _ = ws.next().await;
    }
}

#[tokio::test]
async fn keeper_stream_reconnects_and_delivers_recorded_oracle_writes() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let writes: Vec<TapeWrite> = ORACLE_WRITES
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let later: TapeWrite = serde_json::from_str(LATER_BTC).unwrap();
    let initial = payload(&writes);
    let resumed = payload(&[later, writes[1].clone()]);
    let server = async {
        send_markets(listener.accept().await.unwrap().0).await;
        send_snapshot(listener.accept().await.unwrap().0, initial.clone(), true)
            .await;
        send_snapshot(
            listener.accept().await.unwrap().0,
            resumed.clone(),
            false,
        )
        .await;
    };

    let (tx, mut rx) = mpsc::channel(1);
    let http = format!("http://{address}");
    let ws = format!("ws://{address}");
    let stream = oracle_stream(&http, &ws, tx);
    let observed = async {
        let Update::Markets(markets) = rx.recv().await.unwrap() else {
            panic!("expected market catalogue");
        };
        assert_eq!(markets[&3].symbol, "BTC");
        assert!(
            matches!(rx.recv().await, Some(Update::Prices(payload)) if payload == initial)
        );
        assert!(matches!(rx.recv().await, Some(Update::Disconnected)));
        assert!(
            matches!(rx.recv().await, Some(Update::Prices(payload)) if payload == resumed)
        );
    };
    time::timeout(Duration::from_secs(10), async {
        tokio::select! {
            () = observed => {}
            () = server => panic!("unexpected Keeper loopback shutdown"),
            () = stream => panic!("unexpected engine stream shutdown"),
        }
    })
    .await
    .unwrap();
}
