use std::{
    fs::{self, File},
    io::Write,
    path::Path,
    process::{Command, Output},
};

use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

fn run(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sai"))
        .env("SAI_HOME", home)
        .args(["paper", "--json"])
        .args(args)
        .output()
        .unwrap()
}

fn success(home: &Path, args: &[&str]) -> Value {
    let output = run(home, args);
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn event(account: &str, run_id: &str, ts: &str, fields: Value) -> Value {
    let mut row = json!({"v":1, "ts":ts, "account":account, "runId":run_id, "origin":"cli"});
    row.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    row
}

fn fixture() -> TempDir {
    let home = tempdir().unwrap();
    let paper = home.path().join("paper");
    fs::create_dir_all(paper.join("prices")).unwrap();
    let mut journal = File::create(paper.join("journal.jsonl")).unwrap();
    let start = |capital, source| json!({"kind":"run_started", "capitalUsd":capital, "source":source, "relayDelayBlocks":2});
    let place = json!({"kind":"order_placed", "orderId":"order,one", "market":"BTC", "side":"long", "type":"market", "collateralUsd":480.0,
        "leverage":10.0, "slippagePct":1.0, "referencePrice":48000.0, "placedBlock":51882400, "reason":"quote, \"watch\"\nline"});
    let fill = json!({"kind":"order_filled", "orderId":"order,one", "positionId":"position-1", "price":48000.0, "block":51882403, "feeUsd":1.0, "fillSlippageUsd":0.5});
    for row in [
        event("local", "one", "2026-12-09T08:00:00Z", start(1000, "init")),
        event(
            "local",
            "one",
            "2026-12-09T09:00:00Z",
            json!({"kind":"funded", "amountUsd":100.0}),
        ),
        event(
            "local",
            "one",
            "2026-12-09T10:00:00Z",
            json!({"kind":"run_ended"}),
        ),
        event("local", "two", "2026-12-10T08:00:00Z", start(2000, "reset")),
        event(
            "0x1111111111111111111111111111111111111111",
            "two",
            "2026-12-10T08:03:00Z",
            start(99999, "init"),
        ),
        event("local", "two", "2026-12-10T08:25:00Z", place),
        event("local", "two", "2026-12-10T08:30:00Z", fill),
    ] {
        writeln!(journal, "{row}").unwrap();
    }
    // BTC oracle write recorded from Keeper at block 51882414.
    fs::write(paper.join("prices/2026-12-10.jsonl"), concat!(
        "{\"token\":3,\"symbol\":\"BTC\",\"price\":48013.85,\"block\":51882414,\"blockTs\":\"2026-12-10T08:44:18.587475Z\",\"seenAt\":\"2026-12-10T08:44:19Z\"}\n",
        "{\"token\":3"
    )).unwrap();
    home
}

#[test]
fn report_cli_scopes_the_current_run_and_compares_historical_runs() {
    let home = fixture();
    let pnl = success(
        home.path(),
        &["pnl", "--by", "position", "--until", "2026-12-10T08:45:00Z"],
    );
    assert_eq!(pnl["mode"], "paper");
    assert_eq!(pnl["account"], "local");
    assert_eq!(pnl["runId"], "two");
    assert_eq!(pnl["startingCapitalUsd"], 2000.0);
    assert_eq!(pnl["groups"][0]["positionId"], "position-1");
    assert!((pnl["equityUsd"].as_f64().unwrap() - 2000.3821145833333).abs() < 1e-8);

    let equity = success(
        home.path(),
        &[
            "equity",
            "--interval",
            "1h",
            "--until",
            "2026-12-10T08:45:00Z",
        ],
    );
    assert_eq!(equity["equity"][0]["unmarkedPositions"], 0);
    let compared = success(
        home.path(),
        &["compare", "one", "two", "--until", "2026-12-10T08:45:00Z"],
    );
    assert_eq!(compared["runs"][0]["runId"], "one");
    assert_eq!(compared["runs"][0]["capitalInUsd"], 1100.0);
    assert_eq!(compared["runs"][1]["startingCapitalUsd"], 2000.0);
    assert_eq!(compared["runs"][1]["fills"], 1);

    let verify = success(home.path(), &["verify", "--since", "2026-12-10T08:30:00Z"]);
    assert_eq!(verify["ok"], true);
    assert_eq!(verify["eventsChecked"], 1);
    assert!(
        !run(home.path(), &["equity", "--interval", "30m"])
            .status
            .success()
    );
    assert!(
        !run(
            home.path(),
            &["stats", "--since", "2026-12-11", "--until", "2026-12-10"]
        )
        .status
        .success()
    );
    assert!(
        !run(home.path(), &["compare", "one", "missing"])
            .status
            .success()
    );
}

#[test]
fn report_exports_jsonl_and_csv_and_preserves_existing_files() {
    let home = fixture();
    let result = success(
        home.path(),
        &[
            "export",
            "--since",
            "2026-12-10T08:30:00Z",
            "--until",
            "2026-12-10T08:45:00Z",
        ],
    );
    let files = result["files"].as_array().unwrap();
    assert_eq!(files.len(), 4);
    assert_eq!(files[0]["rows"], 1);
    let fill: Value =
        serde_json::from_str(&fs::read_to_string(files[1]["path"].as_str().unwrap()).unwrap())
            .unwrap();
    assert_eq!(fill["market"], "BTC");
    assert_eq!(fill["fillSlippageUsd"], 0.5);
    assert_eq!(files[2]["rows"], 0);
    assert_eq!(files[3]["rows"], 1);

    let dir = tempdir().unwrap();
    let args = [
        "export",
        "--format",
        "csv",
        "--out",
        dir.path().to_str().unwrap(),
        "--until",
        "2026-12-10T08:45:00Z",
    ];
    fs::write(dir.path().join("fills.csv"), "keep this file").unwrap();
    assert!(!run(home.path(), &args).status.success());
    assert_eq!(
        fs::read_to_string(dir.path().join("fills.csv")).unwrap(),
        "keep this file"
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    fs::remove_file(dir.path().join("fills.csv")).unwrap();
    let result = success(home.path(), &args);
    assert_eq!(result["format"], "csv");
    let journal = fs::read_to_string(dir.path().join("journal.csv")).unwrap();
    assert!(journal.starts_with("v,ts,account,runId,origin,kind,"));
    assert!(journal.contains("\"order,one\""));
    assert!(journal.contains("\"quote, \"\"watch\"\"\nline\""));
}
