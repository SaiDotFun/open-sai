use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use sai_core::paper::{
    events::{
        Close, CloseType, Event, EventKind, NonFillReason, Order, OrderType, Origin, RunSource,
        Side,
    },
    journal::{PaperPaths, append},
};
use sai_core::storage::{Session, Storage};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};
use zeroize::Zeroizing;

const ACCOUNT: &str = "0x1111111111111111111111111111111111111111";
const RUN: &str = "paper-positions-run";

#[test]
fn account_overview_positions_and_balances_use_keeper_marks() {
    let home = journal();
    let (endpoint, keeper) = keeper_fixture(6);
    let positions = read(&home, &["account", "positions", ACCOUNT], Some(&endpoint));
    let trades = positions["perp"]["trades"].as_array().unwrap();
    assert_eq!(trades.len(), 2);
    let btc = &trades[0];
    assert_eq!(btc["trader"], ACCOUNT);
    assert_eq!(btc["tradeType"], "trade");
    assert_eq!(btc["perpBorrowing"]["marketId"], 7);
    assert_eq!(btc["openPrice"], 48_000.0);
    assert_eq!(btc["markPriceUsd"], 48_135.85);
    assert_eq!(btc["markSource"]["sourceBlock"], 51_882_142);
    near(&btc["state"]["liquidationPrice"], 28_800.0);
    assert_eq!(btc["tp"], 50_000.0);
    assert_eq!(btc["sl"], 45_000.0);
    assert!(btc["takeProfitDistancePercent"].as_f64().unwrap() > 0.0);
    assert!(btc["stopLossDistancePercent"].as_f64().unwrap() > 0.0);
    assert!(btc["timeOpenSeconds"].as_i64().is_some());
    near(&btc["unrealizedPnlUsd"], 198.0 * 135.85 / 48_000.0);
    assert_eq!(trades[1]["tradeType"], "stop");

    let overview = read(
        &home,
        &["account", "overview", "--as", ACCOUNT],
        Some(&endpoint),
    );
    assert_eq!(
        overview["positions"]["data"]["items"][0]["markPriceUsd"],
        48_135.85
    );
    assert_eq!(overview["pendingOrders"]["data"][0]["id"], "resting");
    assert_eq!(overview["prices"]["data"][0]["usd"], 48_135.85);

    let balances = read(&home, &["account", "balances", ACCOUNT], Some(&endpoint));
    keeper.join().unwrap();
    assert_eq!(balances["startingCapitalUsd"], 10_000.0);
    assert_eq!(balances["fundedUsd"], 200.0);
    assert_eq!(balances["withdrawnUsd"], 50.0);
    assert_eq!(balances["netFundingUsd"], 150.0);
    assert_eq!(balances["marginInUseUsd"], 174.0);
    near(&balances["balanceUsd"], 10_158.0);
    near(&balances["availableUsd"], 9_984.0);
    near(&balances["equityUsd"], 10_158.0 + 198.0 * 135.85 / 48_000.0);
    assert_eq!(
        balances["data"]["userBalances"][0]["token_info"]["symbol"],
        "USDC"
    );
}

#[test]
fn orders_lists_resting_and_armed_triggers_with_an_all_option() {
    let home = journal();
    let (endpoint, keeper) = keeper_fixture(4);
    let resting = read(&home, &["orders"], Some(&endpoint));
    let all = read(&home, &["orders", "--all"], Some(&endpoint));
    keeper.join().unwrap();

    let rows = resting["orders"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["orderId"], "resting");
    assert_eq!(rows[0]["armedBlock"], 51_882_130);
    assert_eq!(rows[0]["triggerPrice"], 47_000.0);
    assert_eq!(rows[0]["markPrice"], 48_135.85);
    near(&rows[0]["distancePercent"], 100.0 * 1_135.85 / 48_135.85);
    assert_eq!(rows[1]["positionId"], "open-btc");
    assert_eq!(rows[1]["type"], "tp");
    assert_eq!(rows[1]["armedBlock"], 51_882_140);
    assert_eq!(rows[2]["type"], "sl");

    let rows = all["orders"].as_array().unwrap();
    assert_eq!(rows.len(), 7);
    assert!(rows.iter().any(|row| row["status"] == "filled"));
    assert!(rows.iter().any(|row| row["reason"] == "slippage"));
    assert!(rows.iter().any(|row| row["status"] == "cancelled"));
}

#[test]
fn fills_join_outcomes_to_placements_and_filter_on_outcome_time() {
    let home = journal();
    let value = read(&home, &["fills"], None);
    let fills = value["fills"].as_array().unwrap();
    assert_eq!(fills.len(), 4);
    assert_eq!(fills[0]["reason"], "cancelled");
    assert_eq!(fills[1]["reason"], "slippage");
    assert_eq!(fills[1]["referencePrice"], 48_000.0);
    assert!(fills[1]["fillPrice"].is_null());
    assert!(fills[0]["block"].is_null());
    assert_eq!(fills[1]["block"], 51_882_141);
    assert_eq!(fills[3]["referencePrice"], 48_000.0);
    assert_eq!(fills[3]["fillPrice"], 48_000.0);
    assert_eq!(fills[3]["fillSlippageUsd"], 0.125);
    assert_eq!(fills[3]["feeUsd"], 1.0);
    assert_eq!(fills[3]["block"], 51_882_125);

    let filtered = read(
        &home,
        &[
            "fills",
            "--since",
            "2026-12-10T03:30:00-05:00",
            "--market",
            "btc",
        ],
        None,
    );
    assert_eq!(filtered["fills"].as_array().unwrap().len(), 2);
    assert_eq!(filtered["fills"][0]["orderId"], "missed");
    assert_eq!(filtered["fills"][1]["orderId"], "filled");
}

#[test]
fn history_reports_close_pnl_fees_and_hold_time_without_keeper() {
    let home = journal();
    let history = read(&home, &["account", "history", ACCOUNT], None);
    let rows = history["perp"]["tradeHistory"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let close = &rows[0];
    assert_eq!(close["trade"]["trader"], ACCOUNT);
    assert_eq!(close["tradeChangeType"], "position_closed_tp");
    assert_eq!(close["market"], "ETH");
    assert_eq!(close["exitPriceUsd"], 1_600.0);
    assert_eq!(close["realizedPnlUsd"], 10.0);
    assert_eq!(close["feesUsd"], 1.0);
    assert_eq!(close["holdTimeSeconds"], 120);
    assert_eq!(close["closeType"], "tp");

    let output = sai(&home)
        .args(["paper", "account", "history", ACCOUNT])
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Exit 1600  PnL 10  Fees 1  Held 120s  tp"));
}

#[test]
fn empty_account_reports_no_run_or_positions() {
    let home = tempdir().unwrap();
    let output = sai(&home)
        .args(["paper", "account", "positions", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        value,
        json!({
            "mode": "paper", "account": "local", "runId": null, "perp": {"trades": []}
        })
    );
}

fn near(value: &Value, expected: f64) {
    let actual = value.as_f64().unwrap();
    assert!((actual - expected).abs() < 1e-8, "{actual} != {expected}");
}

fn sai(home: &TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sai"));
    cmd.env("SAI_HOME", home.path())
        .env("SAI_UPDATE_AUTO", "false")
        .env_remove("SAI_ENDPOINT")
        .env_remove("SAI_WS_ENDPOINT")
        .env_remove("SAI_LCD_ENDPOINT");
    cmd
}

fn read(home: &TempDir, args: &[&str], endpoint: Option<&str>) -> Value {
    let mut cmd = sai(home);
    if let Some(endpoint) = endpoint {
        cmd.args(["--endpoint", endpoint]);
    }
    let global_account = if args.first() == Some(&"account") {
        "local"
    } else {
        ACCOUNT
    };
    let output = cmd
        .args(["--as", global_account, "paper", "--json"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["mode"], "paper");
    assert_eq!(value["account"], ACCOUNT);
    assert_eq!(value["runId"], RUN);
    value
}

// Replay one recorded oracle write through Keeper's HTTP response format.
fn keeper_fixture(requests: usize) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let job = thread::spawn(move || {
        let price: Value =
            serde_json::from_str(include_str!("fixtures/paper-oracle-btc.json")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        for _ in 0..requests {
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "Keeper request did not arrive");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut bytes = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((header, value)) = line.split_once(':')
                    && header.eq_ignore_ascii_case("content-length")
                {
                    bytes = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; bytes];
            reader.read_exact(&mut body).unwrap();
            let data = match serde_json::from_slice::<Value>(&body).unwrap()["query"]
                .as_str()
                .unwrap()
            {
                sai_core::keeper::PRICES => {
                    json!({"oracle": {"tokenPricesUsd": [price]}})
                }
                sai_core::keeper::MARKETS => {
                    json!({"perp": {"borrowings": [{
                        "marketId": 0,
                        "baseToken": {"id": 3, "symbol": "BTC"},
                        "collateralToken": {"symbol": "USDC"},
                    }, {
                        "marketId": 7,
                        "baseToken": {"id": 3, "symbol": "BTC"},
                        "collateralToken": {"symbol": "USDC"},
                    }]}})
                }
                query => panic!("Unexpected Keeper query {query}"),
            };
            let response = json!({"data": data}).to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
        }
    });
    (endpoint, job)
}

fn journal() -> TempDir {
    let home = tempdir().unwrap();
    Storage::new(home.path())
        .save_session(Session::new(
            Zeroizing::new("synthetic-session-token".into()),
            ACCOUNT.into(),
            "2099-01-01T00:00:00Z".into(),
            "http://127.0.0.1/query".into(),
        ))
        .unwrap();
    let start = || EventKind::RunStarted {
        capital_usd: 10_000.0,
        relay_delay_blocks: 2,
        source: RunSource::Init,
    };
    let mut order = Order {
        order_id: "filled".into(),
        market: "BTC".into(),
        market_id: Some(7),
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
        placed_block: 51_882_120,
        reason: None,
    };
    let mut events = Vec::new();
    let mut push = |ts: &str, kind| {
        let mut event = Event::new(ACCOUNT, RUN, Origin::Cli, kind);
        event.ts = format!("2026-12-10T{ts}Z");
        events.push(event);
    };
    push("08:00:00", start());
    push("08:05:00", EventKind::Funded { amount_usd: 200.0 });
    push("08:10:00", EventKind::Withdrawn { amount_usd: 50.0 });
    push("08:28:00", EventKind::OrderPlaced(order.clone()));
    push(
        "08:30:00",
        EventKind::OrderFilled {
            order_id: "filled".into(),
            position_id: "open-btc".into(),
            price: 48_000.0,
            block: 51_882_125,
            fee_usd: 1.0,
            fill_slippage_usd: 0.125,
        },
    );
    push(
        "08:30:01",
        EventKind::TpslChanged {
            position_id: "open-btc".into(),
            tp: Some(50_000.0),
            sl: Some(45_000.0),
            armed_block: 51_882_140,
            tp_armed_block: None,
            sl_armed_block: None,
        },
    );
    push(
        "08:31:00",
        EventKind::OrderPlaced(Order {
            order_id: "resting".into(),
            market: "0".into(),
            market_id: None,
            side: Side::Short,
            order_type: OrderType::Stop,
            trigger_price: Some(47_000.0),
            collateral_usd: 75.0,
            placed_block: 51_882_130,
            ..order.clone()
        }),
    );
    push(
        "08:32:00",
        EventKind::OrderPlaced(Order {
            order_id: "eth".into(),
            market: "ETH".into(),
            market_id: None,
            collateral_usd: 50.0,
            reference_price: 1_500.0,
            ..order.clone()
        }),
    );
    push(
        "08:33:00",
        EventKind::OrderFilled {
            order_id: "eth".into(),
            position_id: "closed-eth".into(),
            price: 1_500.0,
            block: 51_882_135,
            fee_usd: 0.5,
            fill_slippage_usd: 0.0,
        },
    );
    push(
        "08:34:00",
        EventKind::PositionPartiallyClosed(Close {
            position_id: "closed-eth".into(),
            price: 1_550.0,
            block: 51_882_138,
            close_type: CloseType::User,
            collateral_usd: 10.0,
            pnl_usd: 2.0,
            fee_usd: 0.25,
        }),
    );
    push(
        "08:35:00",
        EventKind::PositionClosed(Close {
            position_id: "closed-eth".into(),
            price: 1_600.0,
            block: 51_882_140,
            close_type: CloseType::Tp,
            collateral_usd: 40.0,
            pnl_usd: 8.0,
            fee_usd: 0.25,
        }),
    );
    order.order_id = "missed".into();
    push("08:36:00", EventKind::OrderPlaced(order.clone()));
    push(
        "08:36:01",
        EventKind::OrderNotFilled {
            order_id: "missed".into(),
            reason: NonFillReason::Slippage,
            block: Some(51_882_141),
        },
    );
    order.order_id = "cancelled".into();
    order.market = "ETH".into();
    order.market_id = None;
    push("08:37:00", EventKind::OrderPlaced(order));
    push(
        "08:37:01",
        EventKind::OrderCancelled {
            order_id: "cancelled".into(),
        },
    );
    push(
        "08:37:01",
        EventKind::OrderNotFilled {
            order_id: "cancelled".into(),
            reason: NonFillReason::Cancelled,
            block: None,
        },
    );

    events.insert(0, Event::new(ACCOUNT, "old-run", Origin::Cli, start()));
    events.insert(
        1,
        Event::new(ACCOUNT, "old-run", Origin::Cli, EventKind::RunEnded),
    );
    events.push(Event::new("local", "local-run", Origin::Cli, start()));
    append(&PaperPaths::new(home.path()), &events).unwrap();
    home
}
