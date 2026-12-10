use std::{
    fs::{self, OpenOptions},
    io::Write,
    process::Command,
};

use sai_core::paper::{
    events::{Event, EventKind, Origin, RunSource},
    journal::{PaperPaths, append, read},
};
use serde_json::json;

fn started() -> Event {
    Event::new(
        "local",
        "test-run",
        Origin::Cli,
        EventKind::RunStarted {
            capital_usd: 1500.125,
            relay_delay_blocks: 2,
            source: RunSource::Init,
        },
    )
}

#[test]
fn paper_journal_round_trips_and_recovers_a_torn_last_line() {
    let home = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    assert!(read(&paths).unwrap().is_empty());

    let first = started();
    append(&paths, std::slice::from_ref(&first)).unwrap();
    let line = fs::read_to_string(&paths.journal).unwrap();
    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["kind"], "run_started");
    assert_eq!(value["capitalUsd"], 1500.125);
    assert_eq!(value["runId"], "test-run");
    chrono::DateTime::parse_from_rfc3339(value["ts"].as_str().unwrap()).unwrap();

    OpenOptions::new()
        .append(true)
        .open(&paths.journal)
        .unwrap()
        .write_all(b"{\"v\":1,\"kind\":\"funded\",\"amountUsd\":1")
        .unwrap();
    assert_eq!(read(&paths).unwrap(), std::slice::from_ref(&first));

    let second = Event::new(
        "local",
        "test-run",
        Origin::Cli,
        EventKind::Funded { amount_usd: 2.25 },
    );
    append(&paths, std::slice::from_ref(&second)).unwrap();
    assert_eq!(read(&paths).unwrap(), [first, second]);
    assert!(
        fs::read_to_string(&paths.journal)
            .unwrap()
            .starts_with(&line)
    );
}

#[test]
fn paper_journal_skips_unknown_kinds_but_rejects_newer_versions() {
    let home = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    let first = started();
    append(&paths, std::slice::from_ref(&first)).unwrap();

    let mut file = OpenOptions::new()
        .append(true)
        .open(&paths.journal)
        .unwrap();
    let mut value = serde_json::to_value(&first).unwrap();
    value["kind"] = json!("test_future_kind");
    writeln!(file, "{value}").unwrap();
    assert_eq!(read(&paths).unwrap(), std::slice::from_ref(&first));

    value["v"] = json!(2);
    writeln!(file, "{value}").unwrap();
    assert!(read(&paths).unwrap_err().to_string().contains("version 2"));
    let before = fs::read(&paths.journal).unwrap();
    assert!(append(&paths, &[first]).is_err());
    assert_eq!(fs::read(&paths.journal).unwrap(), before);
}

#[test]
fn paper_journal_rejects_corruption_on_a_complete_line() {
    let home = tempfile::tempdir().unwrap();
    let paths = PaperPaths::new(home.path());
    append(&paths, &[started()]).unwrap();
    let mut file = OpenOptions::new()
        .append(true)
        .open(&paths.journal)
        .unwrap();
    writeln!(file, "{{").unwrap();
    assert!(read(&paths).unwrap_err().to_string().starts_with("line 2:"));
}

#[test]
fn paper_journal_creates_the_first_journal_in_a_nested_profile() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("profiles").join("new");
    let paths = PaperPaths::new(&home);
    let event = started();
    append(&paths, std::slice::from_ref(&event)).unwrap();
    assert!(paths.journal_lock.is_file());
    assert_eq!(read(&paths).unwrap(), [event]);
}

#[test]
fn paper_journal_append_worker() {
    let Some(writer) = std::env::var_os("SAI_PAPER_TEST_WRITER") else {
        return;
    };
    let home = std::env::var_os("SAI_HOME").unwrap();
    let paths = PaperPaths::new(home.as_ref());
    for index in 0..12 {
        let name = format!("{}-{index}", writer.to_string_lossy());
        let event = |ordinal| {
            Event::new(
                "local",
                "test-run",
                Origin::Cli,
                EventKind::Command {
                    name: name.clone(),
                    args: json!({"ordinal": ordinal, "fixture": "x".repeat(16_384)}),
                },
            )
        };
        append(&paths, &[event(0), event(1)]).unwrap();
    }
}

#[test]
fn paper_journal_keeps_batches_separate_across_processes() {
    let home = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let spawn = |writer: &str| {
        Command::new(&exe)
            .args(["--exact", "paper_journal_append_worker"])
            .env("SAI_HOME", home.path())
            .env("SAI_PAPER_TEST_WRITER", writer)
            .spawn()
            .unwrap()
    };
    let mut first = spawn("a");
    let mut second = spawn("b");
    assert!(first.wait().unwrap().success());
    assert!(second.wait().unwrap().success());

    let events = read(&PaperPaths::new(home.path())).unwrap();
    assert_eq!(events.len(), 48);
    let mut names = std::collections::BTreeSet::new();
    for pair in events.chunks_exact(2) {
        let [first, second] = pair else {
            unreachable!()
        };
        let EventKind::Command {
            name: first,
            args: first_args,
        } = &first.kind
        else {
            panic!("expected audit event")
        };
        let EventKind::Command {
            name: second,
            args: second_args,
        } = &second.kind
        else {
            panic!("expected audit event")
        };
        assert_eq!(first, second);
        assert_eq!(first_args["ordinal"], 0);
        assert_eq!(second_args["ordinal"], 1);
        assert!(names.insert(first));
    }
}
