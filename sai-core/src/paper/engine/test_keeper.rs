use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tokio_tungstenite::{WebSocketStream, accept_async, tungstenite::Message};

use super::TapeWrite;

pub(super) async fn send_markets(mut stream: TcpStream) {
    let mut body = Vec::new();
    let mut chunk = [0; 4096];
    while !String::from_utf8_lossy(&body).contains("borrowings") {
        let len = stream.read(&mut chunk).await.unwrap();
        assert!(len > 0);
        body.extend_from_slice(&chunk[..len]);
    }
    let response = json!({"data":{"perp":{"borrowings":[
        {"marketId":0,"baseToken":{"id":3,"symbol":"BTC"},"collateralToken":{"symbol":"USDC"},
         "minLeverage":1,"maxLeverage":100,"minPositionSizeUSD":1,
         "openFeePct":0.0005,"closeFeePct":0.0005,"triggerOrderFeePct":0.0001},
        {"marketId":1,"baseToken":{"id":4,"symbol":"ETH"},"collateralToken":{"symbol":"USDC"},
         "minLeverage":1,"maxLeverage":100,"minPositionSizeUSD":1,
         "openFeePct":"0.0005","closeFeePct":"0.0005","triggerOrderFeePct":"0.0001"}
    ]}}});
    let response = response.to_string();
    stream.write_all(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
        response.len()
    ).as_bytes()).await.unwrap();
}

pub(super) fn payload(writes: &[TapeWrite]) -> Value {
    let rows: Vec<_> = writes
        .iter()
        .map(|write| {
            json!({
                "token": {"id":write.token, "symbol":write.symbol},
                "priceUsd": write.price,
                "lastUpdatedBlock": {"block":write.block,"block_ts":write.block_ts}
            })
        })
        .collect();
    json!({"data":{"tokenPricesUsd":rows}})
}

pub(super) async fn send_snapshot(stream: TcpStream, snapshot: Value, disconnect: bool) {
    let mut ws = subscribe(stream).await;
    publish(&mut ws, snapshot).await;
    if disconnect {
        ws.close(None).await.unwrap();
    } else {
        let _ = ws.next().await;
    }
}

pub(super) async fn subscribe(stream: TcpStream) -> WebSocketStream<TcpStream> {
    let mut ws = accept_async(stream).await.unwrap();
    let init = ws.next().await.unwrap().unwrap();
    let init: Value = serde_json::from_str(init.to_text().unwrap()).unwrap();
    assert_eq!(init["type"], "connection_init");
    ws.send(Message::text(r#"{"type":"connection_ack"}"#))
        .await
        .unwrap();
    let subscription = ws.next().await.unwrap().unwrap();
    let subscription: Value = serde_json::from_str(subscription.to_text().unwrap()).unwrap();
    assert_eq!(subscription["type"], "subscribe");
    assert!(
        subscription["payload"]["query"]
            .as_str()
            .unwrap()
            .contains("tokenPricesUsd")
    );
    ws
}

pub(super) async fn publish(ws: &mut WebSocketStream<TcpStream>, snapshot: Value) {
    ws.send(Message::text(
        json!({"id":"1","type":"next","payload":snapshot}).to_string(),
    ))
    .await
    .unwrap();
}
