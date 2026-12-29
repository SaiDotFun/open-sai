use std::{fs, path::Path, process::Command};

use sai_core::{
    paper::{account::resolve, engine::TapeWrite, journal::PaperPaths},
    storage::{Session, Storage},
};
use serde_json::{Value, json};
use tempfile::tempdir;
use zeroize::Zeroizing;

fn sai(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sai"));
    command.env("SAI_HOME", home);
    command.env("SAI_UPDATE_AUTO", "false");
    command
}

fn paper_json(home: &Path, args: &[&str]) -> Value {
    let output = sai(home)
        .args(["paper", "--json"])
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
    assert_eq!(value["account"], "local");
    assert!(value["runId"].is_null());
    value
}

#[test]
fn engine_help_hides_run_and_lists_follow() {
    let home = tempdir().unwrap();
    let help = |args: &[&str]| {
        let output = sai(home.path())
            .args(["paper", "engine"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let engine = help(&["--help"]);
    assert!(engine.contains("start"));
    assert!(
        !engine
            .lines()
            .any(|line| line.trim_start().starts_with("run "))
    );
    assert!(help(&["logs", "--help"]).contains("--follow"));
}

#[test]
fn lists_recorded_prices_and_shows_an_inactive_engine() {
    let home = tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    fs::create_dir_all(&paths.prices).unwrap();
    fs::write(
        paths.prices.join("2026-12-10.jsonl"),
        include_str!("../../sai-core/src/paper/engine/oracle.jsonl"),
    )
    .unwrap();

    let value = paper_json(home.path(), &["tape", "list"]);
    assert_eq!(
        value["days"],
        json!([{"day": "2026-12-10", "markets": {"BTC": 1, "ETH": 1}, "writes": 2}])
    );

    let value = paper_json(home.path(), &["engine", "status"]);
    assert_eq!(value["running"], false);
    assert!(value["status"].is_null());
    let value = paper_json(home.path(), &["engine", "stop"]);
    assert_eq!(value["running"], false);

    fs::write(
        &paths.engine_log,
        "Paper engine started\nPaper engine stopped\n",
    )
    .unwrap();
    let value = paper_json(home.path(), &["engine", "logs"]);
    assert_eq!(
        value["lines"],
        json!(["Paper engine started", "Paper engine stopped"])
    );
}

#[test]
fn review_worker_starts_with_connected_accounts_but_no_active_account() {
    let home = tempdir().unwrap();
    let store = Storage::new(home.path());
    for account in [
        "0x1111111111111111111111111111111111111111",
        "0x2222222222222222222222222222222222222222",
    ] {
        store
            .save_session(Session::new(
                Zeroizing::new("synthetic-session-token".into()),
                account.into(),
                "2099-01-01T00:00:00Z".into(),
                "http://127.0.0.1/query".into(),
            ))
            .unwrap();
    }
    store.delete_session(None).unwrap();
    assert!(resolve(home.path(), None).is_err());
    let engine = |action| {
        sai(home.path())
            .args([
                "--as",
                "local",
                "--endpoint",
                "http://127.0.0.1:1/query",
                "--ws-endpoint",
                "ws://127.0.0.1:1/query",
                "paper",
                "engine",
                action,
                "--json",
            ])
            .output()
            .unwrap()
    };
    let started = engine("start");
    let stopped = engine("stop");
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stdout)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&started.stdout).unwrap()["running"],
        true
    );
    assert!(
        stopped.status.success(),
        "{}",
        String::from_utf8_lossy(&stopped.stdout)
    );
}
#[path = "../../sai-core/src/paper/engine/test_keeper.rs"]
mod keeper;
#[path = "paper_engine/lifecycle.rs"]
mod lifecycle;

#[tokio::test]
async fn reset_settles_at_a_price_written_by_the_engine() {
    use sai_core::{
        paper::{
            engine::{list_prices, run},
            events::{Event, EventKind, Order, OrderType, Origin, Side},
            journal::{append, read},
        },
        settings::{Environment, Flags, Settings},
    };
    use tokio::{
        net::TcpListener,
        time::{Duration, sleep, timeout},
    };

    let home = tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    let init = sai(home.path())
        .args(["paper", "--json", "init"])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let init: Value = serde_json::from_slice(&init.stdout).unwrap();
    let event = |kind| Event::new("local", init["runId"].as_str().unwrap(), Origin::Cli, kind);
    let mark: TapeWrite = serde_json::from_str(
        include_str!("../../sai-core/src/paper/engine/oracle.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let entry_price = 48_000.0;
    let entry_block = mark.block - 1;
    append(
        &paths,
        &[
            event(EventKind::OrderPlaced(Order {
                order_id: "seed".into(),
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
                reference_price: entry_price,
                placed_block: entry_block - 3,
                reason: None,
            })),
            event(EventKind::OrderFilled {
                order_id: "seed".into(),
                position_id: "seed".into(),
                price: entry_price,
                block: entry_block,
                fee_usd: 0.0,
                fill_slippage_usd: 0.0,
            }),
        ],
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let settings = Settings::load(
        &Flags {
            endpoint: Some(format!("http://{}", listener.local_addr().unwrap())),
            ..Flags::default()
        },
        &Environment::new(home.path().to_owned(), |_| None),
    )
    .unwrap();
    let snapshot = keeper::payload(std::slice::from_ref(&mark));
    let server = async {
        keeper::send_markets(crate::loopback::accept_async(&listener).await).await;
        keeper::send_snapshot(
            crate::loopback::accept_async(&listener).await,
            snapshot,
            false,
        )
        .await;
        std::future::pending::<()>().await;
    };
    let recorded = async {
        while list_prices(&paths)
            .unwrap()
            .iter()
            .map(|day| day.writes)
            .sum::<usize>()
            != 1
        {
            sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(Duration::from_secs(5), async {
        tokio::select! {
            result = run(&paths, &settings, Some(&[]), recorded) => assert!(result.unwrap()),
            () = server => unreachable!(),
        }
    })
    .await
    .unwrap();

    let reset = sai(home.path())
        .args(["paper", "--json", "reset"])
        .output()
        .unwrap();
    assert!(
        reset.status.success(),
        "{}",
        String::from_utf8_lossy(&reset.stderr)
    );
    let reset: Value = serde_json::from_slice(&reset.stdout).unwrap();
    assert_eq!(reset["closedPositions"], 1);
    assert_eq!(reset["endedRunId"], init["runId"]);
    let events = read(&paths).unwrap();
    let close = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::PositionClosed(close) => Some(close),
            _ => None,
        })
        .unwrap();
    assert_eq!((close.block, close.price), (mark.block, mark.price));
    assert_eq!(
        close.pnl_usd,
        (mark.price - entry_price) / entry_price * 200.0
    );
}

#[cfg(unix)]
#[tokio::test]
async fn stop_signals_an_engine_blocked_on_the_journal_with_invalid_settings() {
    use sai_core::paper::{
        engine::read_status,
        events::{Event, EventKind, Origin},
    };
    use std::{io::Write, os::unix::process::ExitStatusExt, process::Stdio};
    use tokio::{
        process::Command,
        time::{Duration, sleep, timeout},
    };

    let home = tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    let mut engine = Command::from(sai(home.path()));
    let mut engine = engine
        .args([
            "--endpoint",
            "http://127.0.0.1:1/query",
            "--as",
            "local",
            "paper",
            "engine",
            "run",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    timeout(Duration::from_secs(5), async {
        while read_status(&paths).unwrap().is_none() {
            assert!(engine.try_wait().unwrap().is_none());
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let journal_lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&paths.journal_lock)
        .unwrap();
    journal_lock.lock().unwrap();
    let mut journal = fs::OpenOptions::new()
        .append(true)
        .open(&paths.journal)
        .unwrap();
    let event = Event::new(
        "local",
        "engine",
        Origin::Cli,
        EventKind::Command {
            name: "test".into(),
            args: json!({}),
        },
    );
    serde_json::to_writer(&mut journal, &event).unwrap();
    journal.write_all(b"\n").unwrap();
    journal.sync_all().unwrap();
    fs::write(home.path().join("config.toml"), "[paper\n").unwrap();

    // Give the engine's next heartbeat a chance to observe the locked append.
    sleep(Duration::from_millis(1100)).await;
    let mut stop = Command::from(sai(home.path()));
    let output = timeout(
        Duration::from_secs(6),
        stop.args(["paper", "--json", "engine", "stop"])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["running"], false);
    assert_eq!(value["runId"], Value::Null);
    assert_eq!(
        timeout(Duration::from_secs(1), engine.wait())
            .await
            .unwrap()
            .unwrap()
            .signal(),
        Some(libc::SIGKILL)
    );
    drop(journal_lock);
}

#[path = "../../sai-core/tests/support/loopback.rs"]
mod loopback;
