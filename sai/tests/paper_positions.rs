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
        .args(["--text", "paper", "account", "history", ACCOUNT])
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

#[test]
fn review_1_reserves_post_fee_collateral_and_reports_withdrawable_cash() {
    let home = review_position("BTC", Side::Long, 2.0);
    let (endpoint, keeper) = keeper_with_price(6, 100.0);
    let positions = read(&home, &["account", "positions", ACCOUNT], Some(&endpoint));
    let row = &positions["perp"]["trades"][0];
    assert_eq!(row["collateralUsd"], 98.0);
    assert_eq!(row["sizeUsd"], 196.0);
    assert_eq!(row["state"]["positionValue"], 98_000_000.0);

    let balances = read(&home, &["account", "balances", ACCOUNT], Some(&endpoint));
    assert_eq!(balances["balanceUsd"], 98.0);
    assert_eq!(balances["marginInUseUsd"], 98.0);
    assert_eq!(balances["availableUsd"], 0.0);
    assert_eq!(balances["data"]["userBalances"][0]["amount"], "0");
    assert_eq!(balances["data"]["userBalances"][0]["usd_value"], 0.0);

    let overview = read(
        &home,
        &["account", "overview", "--as", ACCOUNT],
        Some(&endpoint),
    );
    assert_eq!(overview["balances"]["data"]["balance"]["usd"], 0.0);
    keeper.join().unwrap();
}

#[test]
fn review_2_prorates_the_open_fee_on_half_and_almost_full_closes() {
    let (endpoint, keeper) = keeper_with_price(4, 110.0);
    for (reduction, collateral, pnl) in [(50.0, 49.0, 9.80), (99.0, 0.98, 0.196)] {
        let home = review_position("BTC", Side::Long, 2.0);
        append_review(
            &home,
            [EventKind::PositionPartiallyClosed(review_close(
                reduction, 0.0, 0.0,
            ))],
        );
        let positions = read(&home, &["account", "positions", ACCOUNT], Some(&endpoint));
        let row = &positions["perp"]["trades"][0];
        near(&row["collateralUsd"], collateral);
        near(&row["unrealizedPnlUsd"], pnl);
        near(&row["liquidationPriceUsd"], 60.0);
    }
    keeper.join().unwrap();
}

#[test]
fn review_3_caps_unsettled_mark_losses_at_remaining_collateral() {
    let home = review_position("BTC", Side::Long, 20.0);
    let (endpoint, keeper) = keeper_with_price(4, 90.0);
    let overview = read(
        &home,
        &["account", "overview", "--as", ACCOUNT],
        Some(&endpoint),
    );
    let position = &overview["positions"]["data"]["items"][0];
    assert_eq!(position["unrealizedPnlUsd"], -98.0);
    assert_eq!(position["unrealizedPnlPercent"], -100.0);
    assert_eq!(overview["balances"]["paper"]["equityUsd"], 0.0);

    append_review(
        &home,
        [EventKind::PositionPartiallyClosed(review_close(
            33.33336, 0.0, 0.0,
        ))],
    );
    let positions = read(&home, &["account", "positions", ACCOUNT], Some(&endpoint));
    let position = &positions["perp"]["trades"][0];
    assert_eq!(position["collateralAmount"].as_u64(), Some(65_333_307));
    assert_eq!(position["state"]["pnlPct"], -1.0);
    assert_eq!(position["state"]["positionValue"], 0.0);
    keeper.join().unwrap();
}

#[test]
fn round_2_review_1_caps_marked_gains_and_equity_at_the_payout_limit() {
    let home = review_position("BTC", Side::Long, 50.0);
    let (endpoint, keeper) = keeper_with_price(4, 130.0);
    let overview = read(
        &home,
        &["account", "overview", "--as", ACCOUNT],
        Some(&endpoint),
    );
    let position = &overview["positions"]["data"]["items"][0];
    assert_eq!(position["unrealizedPnlUsd"], 882.0);
    assert_eq!(position["unrealizedPnlPercent"], 900.0);
    assert_eq!(overview["balances"]["paper"]["equityUsd"], 980.0);

    let positions = read(&home, &["account", "positions", ACCOUNT], Some(&endpoint));
    let state = &positions["perp"]["trades"][0]["state"];
    assert_eq!(state["pnlPct"], 9.0);
    assert_eq!(state["positionValue"], 980_000_000.0);
    keeper.join().unwrap();
}

#[test]
fn round_2_review_2_documents_the_position_value_fee_basis() {
    let home = tempdir().unwrap();
    let output = sai(&home)
        .args(["paper", "account", "positions", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(help.contains(
        "JSON state.positionValue is post-entry-fee collateral plus capped price PnL, in USDC base units before exit fees."
    ));
}

#[test]
fn review_4_uses_keeper_return_ratios_and_display_percent_points() {
    let home = review_position("BTC", Side::Short, 2.0);
    append_review(
        &home,
        [EventKind::TpslChanged {
            position_id: "position".into(),
            tp: Some(80.0),
            sl: Some(110.0),
            armed_block: 51_882_141,
            tp_armed_block: None,
            sl_armed_block: None,
        }],
    );
    let (endpoint, keeper) = keeper_with_price(6, 90.0);
    let positions = read(&home, &["account", "positions", ACCOUNT], Some(&endpoint));
    let row = &positions["perp"]["trades"][0];
    near(&row["state"]["pnlPct"], 0.20);
    near(&row["unrealizedPnlPercent"], 20.0);

    let overview = read(
        &home,
        &["account", "overview", "--as", ACCOUNT],
        Some(&endpoint),
    );
    let row = &overview["positions"]["data"]["items"][0];
    near(&row["unrealizedPnlPercent"], 20.0);
    near(&row["liquidationDistancePercent"], 100.0 * 50.0 / 90.0);
    near(&row["takeProfitDistancePercent"], 100.0 * 10.0 / 90.0);
    near(&row["stopLossDistancePercent"], 100.0 * 20.0 / 90.0);

    let orders = read(&home, &["orders"], Some(&endpoint));
    near(&orders["orders"][0]["distancePercent"], 100.0 * 10.0 / 90.0);
    near(&orders["orders"][1]["distancePercent"], 100.0 * 20.0 / 90.0);
    keeper.join().unwrap();
}

#[test]
fn review_5_ignores_a_stale_partial_close_in_both_history_and_cash() {
    let home = review_position("BTC", Side::Long, 2.0);
    append_review(
        &home,
        [
            EventKind::PositionClosed(review_close(100.0, 8.0, 0.25)),
            EventKind::PositionPartiallyClosed(review_close(50.0, 4.90, 0.10)),
        ],
    );
    let history = read(&home, &["account", "history", ACCOUNT], None);
    let rows = history["perp"]["tradeHistory"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["realizedPnlUsd"], 8.0);
    assert_eq!(rows[0]["closingFeeUsd"], 0.25);
    assert_eq!(rows[0]["openingFeeUsd"], 2.0);
    let balances = read(&home, &["account", "balances", ACCOUNT], None);
    assert_eq!(balances["balanceUsd"], 105.75);
}

#[test]
fn review_6_prices_by_market_index_and_leaves_ambiguous_symbols_unmarked() {
    let btc = oracle_write(110.0);
    let mut other = oracle_write(130.0);
    other["token"] = json!({"id": 130, "symbol": "btc"});
    let (endpoint, keeper) = serve_keeper(6, move |query| match query {
        sai_core::keeper::PRICES => json!({"oracle": {"tokenPricesUsd": [btc, other]}}),
        sai_core::keeper::MARKETS => json!({"perp": {"borrowings": [
            {"marketId": 0, "baseToken": {"id": 3, "symbol": "BTC"}, "collateralToken": {"symbol": "USDC"}},
            {"marketId": 9, "baseToken": {"id": 130, "symbol": "btc"}, "collateralToken": {"symbol": "USDC"}},
        ]}}),
        query => panic!("Unexpected Keeper query {query}"),
    });
    for (market, id, mark) in [
        ("0", json!(0), json!(110.0)),
        ("9", json!(9), json!(130.0)),
        ("btc", Value::Null, Value::Null),
    ] {
        let home = review_position(market, Side::Long, 2.0);
        let positions = read(&home, &["account", "positions", ACCOUNT], Some(&endpoint));
        let row = &positions["perp"]["trades"][0];
        assert_eq!(row["perpBorrowing"]["marketId"], id);
        assert_eq!(row["markPriceUsd"], mark);
    }
    keeper.join().unwrap();
}

#[test]
fn review_7_matches_live_base_unit_encoding_and_discriminators() {
    let home = review_position("BTC", Side::Long, 2.0);
    append_review(
        &home,
        [
            EventKind::Funded { amount_usd: 100.0 },
            EventKind::OrderPlaced(Order {
                order_id: "limit".into(),
                order_type: OrderType::Limit,
                trigger_price: Some(90.0),
                placed_block: 51_882_141,
                ..review_order("BTC", Side::Long, 2.0)
            }),
        ],
    );
    let (endpoint, keeper) = keeper_with_price(6, 100.0);
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/synthetic_protocol.json")).unwrap();
    let live_trade = &fixture["account_positions_response"]["data"]["perp"]["trades"][0];
    assert!(live_trade["collateralAmount"].is_u64());
    let positions = read(&home, &["account", "positions", ACCOUNT], Some(&endpoint));
    let trades = positions["perp"]["trades"].as_array().unwrap();
    for (row, units, usd) in [
        (&trades[0], 98_000_000, "98"),
        (&trades[1], 100_000_000, "100"),
    ] {
        assert_eq!(row["collateralAmount"].as_u64(), Some(units));
        assert_eq!(row["collateralBaseUnits"], row["collateralAmount"]);
        assert_eq!(
            sai_core::usdc::base_units_usd(&row["collateralAmount"]).as_deref(),
            Some(usd)
        );
    }

    let overview = read(
        &home,
        &["account", "overview", "--as", ACCOUNT],
        Some(&endpoint),
    );
    let data = &overview["positions"]["data"];
    assert_eq!(data["unrealizedPnlBasis"], "grossBeforeFees");
    assert_eq!(data["items"][0]["unrealizedPnlBasis"], "grossBeforeFees");
    assert_eq!(
        data["items"][0]["collateralBaseUnits"].as_u64(),
        Some(98_000_000)
    );

    let balances = read(&home, &["account", "balances", ACCOUNT], Some(&endpoint));
    let live_balance = &fixture["account_balance_ws_payload"]["data"]["userBalances"][0];
    let balance = &balances["data"]["userBalances"][0];
    assert_eq!(balance["token_info"], live_balance["token_info"]);
    assert!(balance["amount"].is_string());
    assert!(sai_core::overview::is_usdc_balance(balance));
    keeper.join().unwrap();
}

#[test]
fn review_8_reports_waiting_market_orders_as_pending_in_every_view() {
    let home = review_position("BTC", Side::Long, 2.0);
    append_review(
        &home,
        [
            EventKind::Funded { amount_usd: 100.0 },
            EventKind::OrderPlaced(Order {
                order_id: "queued".into(),
                placed_block: 51_882_141,
                ..review_order("BTC", Side::Long, 2.0)
            }),
        ],
    );
    let (endpoint, keeper) = keeper_with_price(6, 100.0);
    for args in [&["orders"][..], &["orders", "--all"]] {
        let value = read(&home, args, Some(&endpoint));
        let rows = value["orders"].as_array().unwrap();
        let queued = rows.iter().find(|row| row["orderId"] == "queued").unwrap();
        assert_eq!(queued["type"], "market");
        assert_eq!(queued["status"], "pending");
        assert!(queued["triggerPrice"].is_null());
        assert!(queued["distancePercent"].is_null());
    }
    let overview = read(
        &home,
        &["account", "overview", "--as", ACCOUNT],
        Some(&endpoint),
    );
    let queued = &overview["queuedMarketOrders"]["data"][0];
    assert_eq!(queued["id"], "queued");
    assert_eq!(queued["status"], "pending");
    assert!(
        overview["pendingOrders"]["data"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    keeper.join().unwrap();
}

#[test]
fn review_9_reports_cash_and_orders_when_keeper_has_no_price_snapshot() {
    let home = review_position("BTC", Side::Long, 2.0);
    append_review(
        &home,
        [EventKind::TpslChanged {
            position_id: "position".into(),
            tp: Some(110.0),
            sl: None,
            armed_block: 51_882_141,
            tp_armed_block: None,
            sl_armed_block: None,
        }],
    );
    let (endpoint, keeper) = serve_keeper(8, |query| match query {
        sai_core::keeper::PRICES => json!({"oracle": null}),
        sai_core::keeper::MARKETS => json!({"perp": {"borrowings": []}}),
        query => panic!("Unexpected Keeper query {query}"),
    });
    let balances = read(&home, &["account", "balances", ACCOUNT], Some(&endpoint));
    assert_eq!(balances["startingCapitalUsd"], 100.0);
    assert_eq!(balances["balanceUsd"], 98.0);
    assert_eq!(balances["marginInUseUsd"], 98.0);
    assert_eq!(balances["availableUsd"], 0.0);
    assert!(balances["equityUsd"].is_null());
    assert_eq!(balances["prices"]["error"]["code"], "KEEPER_ERROR");

    let overview = read(
        &home,
        &["account", "overview", "--as", ACCOUNT],
        Some(&endpoint),
    );
    assert_eq!(overview["balances"]["paper"]["balanceUsd"], 98.0);
    assert!(overview["positions"]["data"]["items"][0]["markPriceUsd"].is_null());
    assert!(overview["positions"]["data"]["unrealizedPnlUsd"].is_null());
    assert_eq!(overview["prices"]["error"], balances["prices"]["error"]);

    let positions = read(&home, &["account", "positions", ACCOUNT], Some(&endpoint));
    let row = &positions["perp"]["trades"][0];
    assert_eq!(row["entryPriceUsd"], 100.0);
    assert!(row["markPriceUsd"].is_null());
    assert!(row["unrealizedPnlUsd"].is_null());
    assert_eq!(positions["prices"]["error"], balances["prices"]["error"]);

    let orders = read(&home, &["orders"], Some(&endpoint));
    let row = &orders["orders"][0];
    assert_eq!(row["type"], "tp");
    assert_eq!(row["triggerPrice"], 110.0);
    assert!(row["distancePercent"].is_null());
    assert_eq!(orders["prices"]["error"], balances["prices"]["error"]);
    keeper.join().unwrap();
}

fn review_position(market: &str, side: Side, leverage: f64) -> TempDir {
    let home = connected_home();
    append_review(
        &home,
        [
            EventKind::RunStarted {
                capital_usd: 100.0,
                relay_delay_blocks: 2,
                source: RunSource::Init,
            },
            EventKind::OrderPlaced(review_order(market, side, leverage)),
            EventKind::OrderFilled {
                order_id: "entry".into(),
                position_id: "position".into(),
                price: 100.0,
                block: 51_882_140,
                fee_usd: 2.0,
                fill_slippage_usd: 0.0,
            },
        ],
    );
    home
}

fn review_order(market: &str, side: Side, leverage: f64) -> Order {
    Order {
        order_id: "entry".into(),
        market: market.into(),
        market_id: None,
        side,
        order_type: OrderType::Market,
        collateral_usd: 100.0,
        leverage,
        trigger_price: None,
        slippage_pct: 1.0,
        tp: None,
        requested_tp: None,
        sl: None,
        reference_price: 100.0,
        placed_block: 51_882_137,
        reason: None,
    }
}

fn review_close(collateral_usd: f64, pnl_usd: f64, fee_usd: f64) -> Close {
    Close {
        position_id: "position".into(),
        price: 110.0,
        block: 51_882_141,
        close_type: CloseType::User,
        collateral_usd,
        pnl_usd,
        fee_usd,
    }
}

fn append_review(home: &TempDir, kinds: impl IntoIterator<Item = EventKind>) {
    let events: Vec<_> = kinds
        .into_iter()
        .map(|kind| Event::new(ACCOUNT, RUN, Origin::Cli, kind))
        .collect();
    append(&PaperPaths::new(home.path()), &events).unwrap();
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
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["mode"], "paper");
    assert_eq!(value["account"], ACCOUNT);
    assert_eq!(value["runId"], RUN);
    value
}

fn connected_home() -> TempDir {
    let home = tempdir().unwrap();
    Storage::new(home.path())
        .save_session(Session::new(
            Zeroizing::new("synthetic-session-token".into()),
            ACCOUNT.into(),
            "2099-01-01T00:00:00Z".into(),
            "http://127.0.0.1/query".into(),
        ))
        .unwrap();
    home
}

fn keeper_fixture(requests: usize) -> (String, thread::JoinHandle<()>) {
    keeper_with_markets(requests, 48_135.85, &[0, 7])
}

fn keeper_with_price(requests: usize, price: f64) -> (String, thread::JoinHandle<()>) {
    keeper_with_markets(requests, price, &[0])
}

fn keeper_with_markets(
    requests: usize,
    price: f64,
    ids: &[u64],
) -> (String, thread::JoinHandle<()>) {
    let oracle = oracle_write(price);
    let markets: Vec<_> = ids
        .iter()
        .map(|id| {
            json!({
                "marketId": id,
                "baseToken": {"id": 3, "symbol": "BTC"},
                "collateralToken": {"symbol": "USDC"},
            })
        })
        .collect();
    serve_keeper(requests, move |query| match query {
        sai_core::keeper::PRICES => json!({"oracle": {"tokenPricesUsd": [oracle]}}),
        sai_core::keeper::MARKETS => json!({"perp": {"borrowings": markets}}),
        query => panic!("Unexpected Keeper query {query}"),
    })
}

fn oracle_write(price: f64) -> Value {
    let mut oracle: Value =
        serde_json::from_str(include_str!("fixtures/paper-oracle-btc.json")).unwrap();
    oracle["priceUsd"] = json!(price);
    oracle
}

fn serve_keeper(
    requests: usize,
    response_data: impl Fn(&str) -> Value + Send + 'static,
) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let job = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        for _ in 0..requests {
            let mut socket = loop {
                match crate::loopback::accept(&listener) {
                    Ok(socket) => break socket,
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
            let request: Value = serde_json::from_slice(&body).unwrap();
            let data = response_data(request["query"].as_str().unwrap());
            let response = json!({"data": data}).to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
        }
    });
    (endpoint, job)
}

fn journal() -> TempDir {
    let home = connected_home();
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

#[path = "../../sai-core/tests/support/loopback.rs"]
mod loopback;
