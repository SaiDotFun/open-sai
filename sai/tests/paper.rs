use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use sai_core::paper::{
    engine::{PriceWrite, TapeWrite},
    events::{Event, EventKind, Order, OrderType, Origin, Side},
    journal::{PaperPaths, append, read},
    state::fold,
};
use sai_core::storage::{Session, Storage};
use serde_json::Value;
use zeroize::Zeroizing;

const ORACLE_WRITES: &str = include_str!("fixtures/paper-oracle-writes.jsonl");
const ACCOUNT_A: &str = "0x0123456789012345678901234567890123456789";
const ACCOUNT_B: &str = "0x012345678901234567890123456789012345678a";

fn save_account(home: &Path, address: &str) {
    Storage::new(home)
        .save_session(Session::new(
            Zeroizing::new("synthetic-session-token".into()),
            address.into(),
            "2099-01-01T00:00:00Z".into(),
            "http://127.0.0.1/query".into(),
        ))
        .unwrap();
}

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
        .map(|line| {
            let write: TapeWrite = serde_json::from_str(line).unwrap();
            PriceWrite::from(write)
        })
        .collect()
}

fn placed(write: &PriceWrite, order_id: &str, collateral_usd: f64, side: Side) -> EventKind {
    EventKind::OrderPlaced(order(write, order_id, collateral_usd, side))
}

fn order(write: &PriceWrite, order_id: &str, collateral_usd: f64, side: Side) -> Order {
    Order {
        order_id: order_id.into(),
        market: write.market.clone(),
        market_id: None,
        side,
        order_type: OrderType::Limit,
        collateral_usd,
        leverage: 2.0,
        trigger_price: Some(write.price),
        slippage_pct: 0.1,
        tp: None,
        requested_tp: None,
        sl: None,
        reference_price: write.price,
        placed_block: write.block,
        reason: None,
    }
}

fn seed_reset(
    paths: &PaperPaths,
    market: &str,
    price: f64,
    leverage: f64,
    open_fee: f64,
) -> String {
    let home = paths.root.parent().unwrap();
    let initial = json(home, &["paper", "init"]);
    let run_id = initial["runId"].as_str().unwrap();
    let entry = PriceWrite {
        market: market.into(),
        price,
        block: 14,
        ts: "2026-12-10T08:36:40Z".into(),
        oracle_time_unknown: false,
    };
    let mut order = order(&entry, "position", 100.0, Side::Long);
    order.leverage = leverage;
    let event = |kind| Event::new("local", run_id, Origin::Cli, kind);
    append(
        paths,
        &[
            event(EventKind::OrderPlaced(order)),
            event(EventKind::OrderFilled {
                order_id: "position".into(),
                position_id: "position".into(),
                price,
                block: entry.block,
                fee_usd: open_fee,
                fill_slippage_usd: 0.0,
            }),
        ],
    )
    .unwrap();
    run_id.into()
}

fn write_tape(paths: &PaperPaths, marks: &[(u64, &str, f64)]) {
    use std::io::Write;

    fs::create_dir(&paths.prices).unwrap();
    let mut tape = fs::File::create(paths.prices.join("2026-12-10.jsonl")).unwrap();
    for &(token, symbol, price) in marks {
        serde_json::to_writer(
            &mut tape,
            &TapeWrite {
                token,
                symbol: symbol.into(),
                price,
                block: 15,
                block_ts: None,
                seen_at: "2026-12-10T08:36:42Z".parse().unwrap(),
            },
        )
        .unwrap();
        writeln!(tape).unwrap();
    }
}

#[test]
fn paper_settings_and_cash_commands_use_the_same_profile() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let general = json(path, &["config", "list"]);
    assert!(general["settings"].get("paper.capital_usd").is_none());
    let defaults = json(path, &["config", "list", "--paper"]);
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
    let duplicate = sai(path)
        .args(["--text", "paper", "init"])
        .output()
        .unwrap();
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
    let active = ACCOUNT_A;
    let other = ACCOUNT_B;
    save_account(path, other);
    save_account(path, active);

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
fn paper_fund_follows_an_account_switch_by_the_live_writer() {
    check_paper_funding_after_switch(|path| {
        Storage::new(path).use_session(ACCOUNT_B).unwrap();
    });
}

#[test]
fn paper_fund_follows_an_atomic_session_store_replacement() {
    check_paper_funding_after_switch(|path| {
        let replacement = tempfile::tempdir_in(path).unwrap();
        save_account(replacement.path(), ACCOUNT_A);
        save_account(replacement.path(), ACCOUNT_B);
        // Python publishes the same v3 store through an atomic rename.
        fs::rename(
            replacement.path().join("trader/sessions.json"),
            path.join("trader/sessions.json"),
        )
        .unwrap();
    });
}

fn check_paper_funding_after_switch(switch: impl FnOnce(&Path)) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    save_account(path, ACCOUNT_B);
    save_account(path, ACCOUNT_A);
    let first = json(path, &["paper", "init", "--capital-usd", "100"]);
    assert_eq!(first["account"], ACCOUNT_A);
    json(
        path,
        &["--as", ACCOUNT_B, "paper", "init", "--capital-usd", "200"],
    );

    switch(path);
    let store = path.join("trader/sessions.json");
    let bytes = fs::read(&store).unwrap();
    let mtime = fs::metadata(&store).unwrap().modified().unwrap();
    let output = sai(path)
        .env("SAI_LOG", "true")
        .args(["--json", "paper", "fund", "50"])
        .output()
        .unwrap();
    for stream in [&output.stdout, &output.stderr] {
        assert!(!String::from_utf8_lossy(stream).contains("synthetic-session-token"));
    }
    let deposit = success(&output);
    assert_eq!(deposit["account"], ACCOUNT_B);
    assert_eq!(deposit["balanceUsd"], 250.0);

    for (address, balance) in [(ACCOUNT_A, 100.0), (ACCOUNT_B, 250.0)] {
        assert_eq!(
            json(path, &["--as", address, "paper", "runs"])["runs"][0]["balanceUsd"],
            balance
        );
    }
    assert!(fs::read(&store).unwrap() == bytes);
    assert_eq!(fs::metadata(&store).unwrap().modified().unwrap(), mtime);
    for entry in path.join("logs").read_dir().unwrap() {
        let file = entry.unwrap().path();
        if file
            .extension()
            .is_some_and(|extension| extension == "jsonl")
        {
            assert!(
                !fs::read_to_string(file)
                    .unwrap()
                    .contains("synthetic-session-token")
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn paper_logging_and_errors_never_open_session_files() {
    use rustix::{fs::inotify, io::Errno};
    use std::mem::MaybeUninit;

    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    save_account(path, ACCOUNT_A);
    let init = json(path, &["--as", "local", "paper", "init"]);
    assert_eq!(init["account"], "local");

    let legacy = path.join("trader/session.json");
    fs::write(&legacy, b"unused legacy fixture").unwrap();
    let watch =
        inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC).unwrap();
    inotify::add_watch(
        &watch,
        path.join("trader/sessions.json"),
        inotify::WatchFlags::OPEN,
    )
    .unwrap();
    inotify::add_watch(&watch, &legacy, inotify::WatchFlags::OPEN).unwrap();

    let mut buffer = [MaybeUninit::uninit(); 1024];
    let mut reader = inotify::Reader::new(watch, &mut buffer);
    let output = sai(path)
        .env("SAI_LOG", "true")
        .args(["--json", "--as", "local", "paper", "runs"])
        .output()
        .unwrap();
    assert_eq!(success(&output)["account"], "local");
    assert!(matches!(reader.next(), Err(Errno::AGAIN)));
    assert!(fs::read_dir(path.join("logs")).unwrap().any(|entry| {
        let entry = entry.unwrap();
        entry.file_name().to_string_lossy().starts_with("cli-")
    }));

    for log in ["false", "true"] {
        let output = sai(path)
            .env("SAI_LOG", log)
            .args(["--as", "local", "paper", "withdraw", "10001"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stderr.is_empty());
        let error: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Available cash is 10000")
        );
        assert!(matches!(reader.next(), Err(Errno::AGAIN)));
    }
}

#[test]
fn journal_default_keeps_context_for_empty_and_populated_results() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let read = || {
        let output = sai(path).args(["paper", "journal"]).output().unwrap();
        assert!(output.status.success());
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let empty = read();
    assert_eq!(empty["mode"], "paper");
    assert_eq!(empty["account"], "local");
    assert!(empty["runId"].is_null());
    assert_eq!(empty["events"], serde_json::json!([]));
    let run = json(path, &["paper", "init"]);
    json(path, &["paper", "fund", "100"]);
    let populated = read();
    assert_eq!(populated["runId"], run["runId"]);
    assert!(populated["events"].as_array().unwrap().len() >= 2);
    let terminal = sai(path)
        .args(["--text", "paper", "journal"])
        .output()
        .unwrap();
    assert!(terminal.status.success());
    assert_eq!(
        String::from_utf8(terminal.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>(),
        *populated["events"].as_array().unwrap()
    );
}

#[test]
fn paper_first_init_with_logging_creates_a_nested_profile() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("profiles").join("fresh");
    let output = sai(&home)
        .env("SAI_LOG", "true")
        .args(["--json", "paper", "init"])
        .output()
        .unwrap();
    let book = fold(&read(&PaperPaths::new(&home)).unwrap());
    assert_eq!(
        success(&output)["runId"],
        book.current_run("local").unwrap().id
    );
    assert!(home.join("logs").read_dir().unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("cli-")
    }));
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
        let expected_pnl = signed_move / entry.price * 198.0;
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
fn paper_reset_breaks_tape_ties_by_file_order() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let initial = json(path, &["paper", "init"]);
    let run_id = initial["runId"].as_str().unwrap();
    let paths = PaperPaths::new(path);
    fs::create_dir(&paths.prices).unwrap();
    fs::write(
        paths.prices.join("2026-12-10.jsonl"),
        concat!(
            r#"{"token":3,"symbol":"BTC","price":99,"block":15,"blockTs":null,"seenAt":"2026-12-10T08:36:42.5Z"}"#, "\n",
            r#"{"token":3,"symbol":"BTC","price":100,"block":15,"blockTs":"2026-12-10T08:36:42Z","seenAt":"2026-12-10T08:36:43Z"}"#, "\n",
            r#"{"token":3,"symbol":"BTC","price":110,"block":15,"blockTs":"2026-12-10T03:36:42-05:00","seenAt":"2026-12-10T08:36:44Z"}"#, "\n",
            r#"{"token":3,"symbol":"BTC","price":90,"block":15,"blockTs":"2026-12-10T09:36:41+01:00","seenAt":"2026-12-10T08:36:45Z"}"#, "\n",
        ),
    )
    .unwrap();
    let entry = PriceWrite {
        market: "BTC".into(),
        price: 100.0,
        block: 14,
        ts: "2026-12-10T08:36:40Z".into(),
        oracle_time_unknown: false,
    };
    let event = |kind| Event::new("local", run_id, Origin::Cli, kind);
    append(
        &paths,
        &[
            event(placed(&entry, "btc", 100.0, Side::Long)),
            event(EventKind::OrderFilled {
                order_id: "btc".into(),
                position_id: "btc".into(),
                price: entry.price,
                block: entry.block,
                fee_usd: 0.0,
                fill_slippage_usd: 0.0,
            }),
        ],
    )
    .unwrap();

    json(path, &["paper", "reset"]);
    let book = fold(&read(&paths).unwrap());
    let closed = &book.accounts["local"].runs[run_id].closed_positions[0].close;
    assert_eq!(closed.price, 110.0);
    assert_eq!(closed.pnl_usd, 20.0);
}

#[test]
fn paper_reset_settles_and_caps_pnl_on_remaining_collateral() {
    for (mark, leverage, fee, pnl) in [
        (90.0, 20.0, 0.0, -100.0),
        (200.0, 20.0, 0.0, 900.0),
        (110.0, 100.0, 5.0, 855.0),
        (110.0, 2.0, 10.0, 18.0),
    ] {
        let home = tempfile::tempdir().unwrap();
        let path = home.path();
        let paths = PaperPaths::new(path);
        let run = seed_reset(&paths, "BTC", 100.0, leverage, fee);
        write_tape(&paths, &[(3, "BTC", mark)]);

        json(path, &["paper", "reset"]);
        let book = fold(&read(&paths).unwrap());
        let old = &book.accounts["local"].runs[&run];
        let closed = &old.closed_positions[0].close;
        assert_eq!(closed.price, mark);
        assert_eq!(closed.pnl_usd, pnl);
        assert_eq!(closed.fee_usd, 0.0);
        assert_eq!(old.balance_usd, 10000.0 - fee + pnl);
    }
}

#[test]
fn paper_reset_maps_market_one_to_eth_token_four() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let paths = PaperPaths::new(path);
    let run = seed_reset(&paths, "1", 1500.0, 2.0, 0.0);
    write_tape(&paths, &[(1, "USDC", 1.0008), (4, "ETH", 1464.0)]);

    let response = include_str!("fixtures/mainnet_markets_http.json");
    let (endpoint, server) = serve_market_catalog(response);
    json(path, &["--endpoint", &endpoint, "paper", "reset"]);
    let book = fold(&read(&paths).unwrap());
    let closed = &book.accounts["local"].runs[&run].closed_positions[0].close;
    assert_eq!(closed.price, 1464.0);
    assert!((closed.pnl_usd + 4.80).abs() < 1e-12);
    assert_eq!(closed.fee_usd, 0.0);
    server.join().unwrap();
}

#[test]
fn paper_reset_leaves_run_intact_when_keeper_omits_market_one() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let paths = PaperPaths::new(path);
    let run = seed_reset(&paths, "1", 1500.0, 2.0, 0.0);
    write_tape(&paths, &[(4, "ETH", 900.0)]);
    let before = fs::read(&paths.journal).unwrap();

    let response = r#"{"data":{"perp":{"borrowings":[
        {"marketId":0,"baseToken":{"id":3,"symbol":"BTC"},"collateralToken":{"symbol":"USDC"}}
    ]}}}"#;
    let (endpoint, server) = serve_market_catalog(response);
    let output = sai(path)
        .args(["--endpoint", &endpoint, "--json", "paper", "reset"])
        .output()
        .unwrap();
    server.join().unwrap();
    assert!(
        !output.status.success(),
        "reset accepted a missing market mapping"
    );
    let error: Value = serde_json::from_slice(&output.stdout).unwrap();
    let message = error["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("oracle token mapping for market 1"),
        "{message}"
    );

    assert_eq!(fs::read(&paths.journal).unwrap(), before);
    let book = fold(&read(&paths).unwrap());
    let active = book.current_run("local").unwrap();
    assert_eq!(active.id, run);
    assert_eq!(active.balance_usd, 10_000.0);
    assert_eq!(active.positions["position"].entry_price, 1500.0);
    assert!(active.closed_positions.is_empty());
}

fn serve_market_catalog(response: &'static str) -> (String, std::thread::JoinHandle<()>) {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        thread,
        time::Duration,
    };

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = format!("http://{}/query", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut stream = crate::loopback::accept(&listener).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut request = BufReader::new(&mut stream);
        let mut length = None;
        loop {
            let mut line = String::new();
            assert_ne!(request.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let lower = line.to_ascii_lowercase();
            assert!(!lower.starts_with("authorization:"));
            if let Some(value) = lower.strip_prefix("content-length:") {
                length = Some(value.trim().parse().unwrap());
            }
        }
        let mut body = vec![0; length.unwrap()];
        request.read_exact(&mut body).unwrap();
        let query: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(query["query"], sai_core::keeper::MARKETS);
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len(),
        ).unwrap();
    });

    (endpoint, server)
}

#[test]
fn paper_reset_accepts_core_tape_serialization() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let paths = PaperPaths::new(path);
    let run = seed_reset(&paths, "BTC", 100.0, 2.0, 0.0);
    write_tape(&paths, &[(3, "BTC", 110.0)]);

    json(path, &["paper", "reset"]);
    let book = fold(&read(&paths).unwrap());
    let closed = &book.accounts["local"].runs[&run].closed_positions[0].close;
    assert_eq!(
        (closed.price, closed.block, closed.pnl_usd),
        (110.0, 15, 20.0)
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
        .args(["--text", "paper", "withdraw", "0.01"])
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

#[path = "../../sai-core/tests/support/loopback.rs"]
mod loopback;
