use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use sai_core::paper::{
    engine::PriceWrite,
    events::{Event, EventKind, Order, OrderType, Origin, Side},
    journal::{PaperPaths, append, read},
    state::fold,
};
use serde_json::Value;

const ORACLE_WRITES: &str = include_str!("fixtures/paper-oracle-writes.jsonl");

fn sai(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sai"));
    command
        .env("SAI_HOME", home)
        .env("SAI_UPDATE_AUTO", "false")
        .env("SAI_LOG", "false");
    command
}

fn json(home: &Path, args: &[&str]) -> Value {
    let output = sai(home).arg("--json").args(args).output().unwrap();
    success(&output)
}

fn success(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn oracle() -> Vec<PriceWrite> {
    ORACLE_WRITES
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn placed(write: &PriceWrite, order_id: &str, collateral_usd: f64, side: Side) -> EventKind {
    EventKind::OrderPlaced(Order {
        order_id: order_id.into(),
        market: write.market.clone(),
        side,
        order_type: OrderType::Limit,
        collateral_usd,
        leverage: 2.0,
        trigger_price: Some(write.price),
        slippage_pct: 0.1,
        tp: None,
        sl: None,
        reference_price: write.price,
        placed_block: write.block,
        reason: None,
    })
}

#[test]
fn paper_settings_and_cash_commands_use_the_same_profile() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let defaults = json(path, &["config", "list"]);
    let settings = &defaults["settings"];
    assert_eq!(settings["paper.capital_usd"]["value"], 10_000);
    assert_eq!(settings["paper.relay_delay_blocks"]["value"], 2);
    assert_eq!(settings["paper.engine_idle_minutes"]["value"], 30);

    json(path, &["config", "set", "paper.capital_usd", "1000.25"]);
    json(path, &["config", "set", "paper.relay_delay_blocks", "5"]);
    json(path, &["config", "set", "paper.engine_idle_minutes", "12"]);
    let invalid = sai(path)
        .args(["config", "set", "paper.capital_usd", "NaN"])
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    assert_eq!(
        json(path, &["config", "get", "paper.engine_idle_minutes"])["value"],
        12
    );

    assert_eq!(json(path, &["paper", "runs"])["runId"], Value::Null);
    let initial = success(
        &sai(path)
            .args(["paper", "init", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(initial["mode"], "paper");
    assert_eq!(initial["account"], "local");
    assert_eq!(initial["capitalUsd"], 1000.25);
    assert_eq!(initial["relayDelayBlocks"], 5);
    let run = initial["runId"].as_str().unwrap();
    let duplicate = sai(path).args(["paper", "init"]).output().unwrap();
    assert!(!duplicate.status.success());
    assert!(
        String::from_utf8(duplicate.stderr)
            .unwrap()
            .contains("active paper run already exists")
    );

    let funded = json(path, &["paper", "fund", "25.5"]);
    assert_eq!(funded["balanceUsd"], 1025.75);
    assert_eq!(funded["runId"], run);
    let withdrawn = json(path, &["paper", "withdraw", "0.75"]);
    assert_eq!(withdrawn["balanceUsd"], 1025.0);
    let journal = json(path, &["paper", "journal"]);
    assert_eq!(journal["events"][2]["kind"], "funded");
    assert_eq!(journal["events"][4]["kind"], "withdrawn");
    assert_eq!(
        json(path, &["paper", "runs"])["runs"][0]["balanceUsd"],
        1025.0
    );
}

#[test]
fn paper_account_and_journal_are_isolated_by_identity() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let trader = path.join("trader");
    fs::create_dir(&trader).unwrap();
    let active = "0x0123456789012345678901234567890123456789";
    let other = "0x012345678901234567890123456789012345678a";
    fs::write(trader.join("active-account"), active).unwrap();
    fs::create_dir(trader.join("sessions.json")).unwrap();

    let a = json(path, &["paper", "init"]);
    let b = json(
        path,
        &["--as", other, "paper", "init", "--capital-usd", "50"],
    );
    assert_eq!(a["account"], active);
    assert_eq!(b["account"], other);
    assert_ne!(a["runId"], b["runId"]);
    let selected = json(path, &["paper", "journal", "--all-runs"]);
    assert_eq!(selected["events"].as_array().unwrap().len(), 2);
    assert!(
        selected["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["account"] == active)
    );
    let run = b["runId"].as_str().unwrap();
    let mismatch = sai(path)
        .args(["paper", "journal", "--run", run])
        .output()
        .unwrap();
    assert!(!mismatch.status.success());
}

#[test]
fn paper_reset_uses_latest_recorded_marks_and_releases_margin() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let initial = json(path, &["paper", "init", "--capital-usd", "1000"]);
    let run_id = initial["runId"].as_str().unwrap();
    let paths = PaperPaths::new(path);
    fs::create_dir(&paths.prices).unwrap();
    fs::write(
        paths.prices.join("2026-12-10.jsonl"),
        format!("{ORACLE_WRITES}{{"),
    )
    .unwrap();
    let writes = oracle();
    let mut events = Vec::new();
    for (index, side) in [(2, Side::Long), (3, Side::Short)] {
        let entry = &writes[index];
        let id = format!("trade-{index}");
        events.push(Event::new(
            "local",
            run_id,
            Origin::Cli,
            placed(entry, &id, 100.0, side),
        ));
        events.push(Event::new(
            "local",
            run_id,
            Origin::Engine,
            EventKind::OrderFilled {
                order_id: id.clone(),
                position_id: id,
                price: entry.price,
                block: entry.block,
                fee_usd: 1.0,
                fill_slippage_usd: 0.0,
            },
        ));
    }
    events.push(Event::new(
        "local",
        run_id,
        Origin::Cli,
        placed(&writes[2], "resting", 10.0, Side::Long),
    ));
    append(&paths, &events).unwrap();

    let result = json(
        path,
        &[
            "paper",
            "reset",
            "--capital-usd",
            "2000",
            "--relay-delay-blocks",
            "0",
        ],
    );
    assert_eq!(result["endedRunId"], run_id);
    assert_ne!(result["runId"], run_id);
    assert_eq!(result["closedPositions"], 2);
    assert_eq!(result["cancelledOrders"], 1);
    assert_eq!(result["relayDelayBlocks"], 0);
    let book = fold(&read(&paths).unwrap());
    let old = &book.accounts["local"].runs[run_id];
    assert!(old.orders.is_empty() && old.positions.is_empty());
    assert_eq!(old.closed_positions.len(), 2);
    for (index, closed) in old.closed_positions.iter().enumerate() {
        let mark = &writes[index];
        let entry = &writes[index + 2];
        let signed_move = if index == 0 {
            mark.price - entry.price
        } else {
            entry.price - mark.price
        };
        let expected_pnl = signed_move / entry.price * 200.0;
        assert_eq!(closed.close.price, mark.price);
        assert_eq!(closed.close.block, mark.block);
        assert!((closed.close.pnl_usd - expected_pnl).abs() < 1e-12);
        assert_eq!(closed.close.fee_usd, 0.0);
    }
    let new = book.current_run("local").unwrap();
    assert_eq!(new.balance_usd, 2000.0);
    assert_eq!(new.margin_in_use_usd(), 0.0);
    let archived = json(path, &["paper", "journal", "--run", run_id]);
    assert_eq!(archived["runId"], run_id);
    assert!(
        archived["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["kind"] == "run_ended")
    );
    assert_eq!(
        json(path, &["paper", "runs"])["runs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn paper_init_recovers_after_a_legacy_run_end_with_no_successor() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let first = json(path, &["paper", "init"]);
    let run_id = first["runId"].as_str().unwrap();
    append(
        &PaperPaths::new(path),
        &[Event::new(
            "local",
            run_id,
            Origin::Cli,
            EventKind::RunEnded,
        )],
    )
    .unwrap();
    assert_eq!(json(path, &["paper", "runs"])["runId"], Value::Null);
    assert_ne!(json(path, &["paper", "init"])["runId"], run_id);
}

#[test]
fn paper_withdraw_reserves_margin_at_decimal_boundary() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let initial = json(path, &["paper", "init", "--capital-usd", "0.3"]);
    let run_id = initial["runId"].as_str().unwrap();
    append(
        &PaperPaths::new(path),
        &[Event::new(
            "local",
            run_id,
            Origin::Cli,
            placed(&oracle()[0], "reserved", 0.1, Side::Long),
        )],
    )
    .unwrap();

    let receipt = json(path, &["paper", "withdraw", "0.2"]);
    assert_eq!(receipt["balanceUsd"], 0.1);
    assert_eq!(receipt["availableUsd"], 0.0);
    let rejected = sai(path)
        .args(["paper", "withdraw", "0.01"])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(
        String::from_utf8(rejected.stderr)
            .unwrap()
            .contains("Available cash is 0 USD")
    );
}

#[test]
fn paper_concurrent_withdrawals_cannot_spend_the_same_cash() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    json(path, &["paper", "init", "--capital-usd", "100"]);
    let spawn = || {
        sai(path)
            .args(["paper", "withdraw", "70"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    };
    let mut first = spawn();
    let mut second = spawn();
    assert_ne!(
        first.wait().unwrap().success(),
        second.wait().unwrap().success()
    );
    assert_eq!(
        json(path, &["paper", "runs"])["runs"][0]["balanceUsd"],
        30.0
    );
}
