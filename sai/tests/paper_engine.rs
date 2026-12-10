use std::{fs, path::Path, process::Command};

use sai_core::paper::journal::PaperPaths;
use serde_json::{Value, json};
use tempfile::tempdir;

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
