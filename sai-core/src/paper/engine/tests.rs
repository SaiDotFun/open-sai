use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_tungstenite::{accept_async, tungstenite::Message};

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

fn payload(writes: &[TapeWrite]) -> Value {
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

async fn send_snapshot(stream: TcpStream, snapshot: Value, disconnect: bool) {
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
async fn engine_records_oracle_writes_and_journals_reconnects() {
    use crate::{
        paper::events::{Order, OrderType, RunSource, Side},
        settings::{Environment, Flags},
    };

    let home = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let settings = Settings::load(
        &Flags {
            endpoint: Some(format!("http://{addr}")),
            ..Flags::default()
        },
        &Environment::new(home.path().to_owned(), |_| None),
    )
    .unwrap();
    let first: Vec<TapeWrite> = ORACLE_WRITES
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let later: TapeWrite = serde_json::from_str(LATER_BTC).unwrap();
    let first_block = first[0].block;
    let later_block = later.block;
    let day = Utc::now().date_naive();

    let prior = EngineStatus::new(Utc::now() - chrono::Duration::minutes(5), None);
    {
        let _lock = try_lock(&paths).unwrap().unwrap();
        prior.save(&paths).unwrap();
    }
    journal::append(
        &paths,
        &[Event::new(
            "local",
            "run",
            Origin::Cli,
            EventKind::RunStarted {
                capital_usd: 10_000.0,
                relay_delay_blocks: 2,
                source: RunSource::Init,
            },
        )],
    )
    .unwrap();

    let (stop, stopped) = tokio::sync::oneshot::channel();
    let work = run(&paths, &settings, Some(&[]), async {
        let _ = stopped.await;
    });
    let server = async {
        send_markets(listener.accept().await.unwrap().0).await;
        send_snapshot(listener.accept().await.unwrap().0, payload(&first), true).await;
        send_snapshot(
            listener.accept().await.unwrap().0,
            payload(&[later, first[1].clone()]),
            false,
        )
        .await;
    };
    let check = async {
        loop {
            if let Ok(writes) = read_prices(&paths, day)
                && writes.len() == 2
            {
                assert_eq!(writes[0].block, first_block);
                assert_eq!(writes[0].block_ts.as_deref(), Some("1970-01-01T00:00:00Z"));
                break;
            }
            time::sleep(Duration::from_millis(10)).await;
        }
        journal::append(
            &paths,
            &[Event::new(
                "local",
                "run",
                Origin::Cli,
                EventKind::OrderPlaced(Order {
                    order_id: "after-start".into(),
                    market: "BTC".into(),
                    side: Side::Long,
                    order_type: OrderType::Market,
                    collateral_usd: 100.0,
                    leverage: 2.0,
                    trigger_price: None,
                    slippage_pct: 1.0,
                    tp: None,
                    sl: None,
                    reference_price: first[0].price,
                    placed_block: first_block,
                    reason: None,
                }),
            )],
        )
        .unwrap();
        loop {
            if let Some(status) = read_status(&paths).unwrap()
                && status.last_write_block == Some(later_block)
            {
                assert_eq!(status.open_orders, 0);
                assert_eq!(status.open_positions, 1);
                assert_eq!(status.markets_watched, ["BTC", "ETH"]);
                break;
            }
            time::sleep(Duration::from_millis(10)).await;
        }
        stop.send(()).unwrap();
        pending::<()>().await;
    };

    time::timeout(Duration::from_secs(10), async {
        tokio::select! {
            result = work => assert!(result.unwrap()),
            () = server => panic!("unexpected Keeper loopback shutdown"),
            () = check => unreachable!(),
        }
    })
    .await
    .unwrap();
    assert!(!is_running(&paths).unwrap());
    let prices = read_prices(&paths, day).unwrap();
    assert_eq!(
        prices.iter().map(|write| write.block).collect::<Vec<_>>(),
        [first_block, first_block, later_block]
    );
    let events = journal::read(&paths).unwrap();
    assert!(matches!(events[1].kind, EventKind::EngineStarted));
    assert!(matches!(
        events.last().unwrap().kind,
        EventKind::EngineStopped
    ));
    let gaps: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::Gap {
                from_block,
                to_block,
                from_ts,
                ..
            } => Some((*from_block, *to_block, from_ts.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(gaps.len(), 2);
    assert_eq!(gaps[0], (0, first_block, prior.heartbeat_at.as_str()));
    assert_eq!((gaps[1].0, gaps[1].1), (first_block, later_block));
    let fill = events.iter().find_map(|event| match &event.kind {
        EventKind::OrderFilled {
            order_id,
            block,
            price,
            fee_usd,
            ..
        } => Some((order_id.as_str(), *block, *price, *fee_usd)),
        _ => None,
    });
    assert_eq!(
        fill,
        Some(("after-start", later_block, prices[2].price, 0.1))
    );
}
