use super::*;
use sai_core::log::query;
use std::io::Write;

const RUN: &str = "1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a";
const CALL: &str = "4d4d4d4d4d4d";
const STAMP: &str = "2026-11-23T00:00:00.000Z";

pub(super) fn read(home: &Path) -> Vec<Value> {
    let mut rows = Vec::new();
    for file in fs::read_dir(home.join("logs")).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_some_and(|x| x == "jsonl") {
            rows.extend(
                fs::read_to_string(path)
                    .unwrap()
                    .lines()
                    .map(|l| serde_json::from_str::<Value>(l).unwrap()),
            );
        }
    }
    rows.sort_by_key(|r| (r["runId"].as_str().unwrap().to_owned(), r["seq"].as_u64()));
    rows
}

pub(super) fn event(name: &str, seq: u32, fields: Value) -> Value {
    let mut row = json!({"schema":2,"ts":STAMP,"level":"info","event":name,"surface":"cli","pid":42,"version":"0.1.1","runId":RUN,"seq":seq});
    row.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    row
}

fn seed(home: &Path, rows: impl IntoIterator<Item = Value>) {
    let logs = home.join("logs");
    fs::create_dir_all(&logs).unwrap();
    for row in rows {
        let name = format!(
            "{}-{}.jsonl",
            row["surface"].as_str().unwrap(),
            &row["ts"].as_str().unwrap()[..10]
        );
        writeln!(
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(logs.join(name))
                .unwrap(),
            "{row}"
        )
        .unwrap();
    }
}

fn seq(report: &Value) -> Vec<u32> {
    report["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["seq"].as_u64().unwrap() as u32)
        .collect()
}

#[test]
fn run_pages() {
    let h = tempdir().unwrap();
    seed(
        h.path(),
        (1..=160).map(|i| {
            if i % 2 == 1 {
                event("command.end", i, json!({"error":MARKER}))
            } else {
                event("mcp.tool_result", i, json!({"surface":"mcp","callId":CALL}))
            }
        }),
    );
    let first = query::run(h.path(), RUN, None, |_| false).unwrap();
    let cursor = first["nextBefore"].as_str().unwrap();
    assert!(cursor.starts_with(STAMP));
    let second = query::run(h.path(), RUN, Some(cursor), |_| false).unwrap();
    assert!(second.get("nextBefore").is_none());
    assert_eq!(
        [seq(&second), seq(&first)].concat(),
        (1..=160).collect::<Vec<_>>()
    );
    assert!(!first.to_string().contains(MARKER));
    assert_eq!(
        seq(&query::run(h.path(), CALL, None, |_| false).unwrap()).len(),
        80
    );
    assert!(seq(&query::run(h.path(), RUN, Some(STAMP), |_| false).unwrap()).is_empty());
}

#[test]
fn stats_pages() {
    let h = tempdir().unwrap();
    seed(h.path(),(1..=260).map(|i|if i%2==1{event("log.dropped",i,json!({"count":1}))}else{event("keeper.request",i,json!({"surface":"mcp","operation":"prices","durationMs":i,"code":"KEEPER_ERROR"}))}));
    let first = query::stats(h.path(), None, None).unwrap();
    let second = query::stats(h.path(), None, Some(first["nextBefore"].as_str().unwrap())).unwrap();
    assert!(second.get("nextBefore").is_none());
    for (page, gaps, count) in [(&first, 128, 129), (&second, 2, 1)] {
        assert_eq!(page["gaps"].as_array().unwrap().len(), gaps);
        assert_eq!(page["keeper"]["prices"]["count"], count);
        assert_eq!(page["errors"]["KEEPER_ERROR"], count);
    }
}

fn anchor(i: u32) -> Value {
    event(
        "intent.status",
        i,
        json!({"commandId":"3c".repeat(16),"intentKey":KEY,"addr":ADDR,"endpointId":format!("h1_{}","5e".repeat(32)),"status":"pending"}),
    )
}

#[test]
fn intent_scope() {
    let h = tempdir().unwrap();
    seed(
        h.path(),
        [
            event(
                "command.start",
                1,
                json!({"commandId":"3c".repeat(16),"argv":[MARKER]}),
            ),
            anchor(2),
            event("command.end", 3, json!({"commandId":"3c".repeat(16)})),
            event("log.dropped", 4, json!({"count":3})),
            event("log.dropped", 5, json!({"count":7,"runId":"2b".repeat(16)})),
            event(
                "intent.status",
                6,
                json!({"intentKey":KEY,"addr":ADDR,"endpoint":ENDPOINT}),
            ),
        ],
    );
    let report = cli(h.path(), &["logs", "intent", KEY, "--offline"]);
    assert_eq!(seq(&report), [1, 2, 3]);
    assert_eq!(report["gaps"][0]["count"], 3);
    assert_eq!(report["unattributedGaps"][0]["count"], 7);
    assert!(
        report["scopeWarning"]
            .as_str()
            .unwrap()
            .contains("Older events")
    );
    assert!(!report.to_string().contains(MARKER));
}

#[test]
fn intent_pages() {
    let h = tempdir().unwrap();
    seed(
        h.path(),
        [event(
            "command.start",
            1,
            json!({"commandId":"3c".repeat(16),"ts":"2026-11-22T23:59:59.999Z"}),
        )],
    );
    seed(h.path(), (2..=129).map(anchor));
    let first = cli(h.path(), &["logs", "intent", KEY, "--offline"]);
    assert_eq!(seq(&first), (2..=129).collect::<Vec<_>>());
    let mut conflict = anchor(130);
    conflict["addr"] = json!(format!("0x{}", "34".repeat(20)));
    seed(h.path(), [conflict]);
    let second = cli(
        h.path(),
        &[
            "logs",
            "intent",
            KEY,
            "--offline",
            "--before",
            first["nextBefore"].as_str().unwrap(),
        ],
    );
    assert_eq!(seq(&second), [1]);
    assert!(second.get("nextBefore").is_none());
}

#[test]
fn retained_rows() {
    let h = tempdir().unwrap();
    let private = format!("https://example.invalid/path?key={MARKER}");
    seed(
        h.path(),
        [
            event(
                "command.start",
                1,
                json!({"argv":["config","set","keeper.endpoint",private],"endpoint":private,"error":MARKER}),
            ),
            event(
                "mcp.tool_call",
                2,
                json!({"surface":"mcp","tool":"preview_close","arguments":{"addr":{"nested":[private]},"trade_id":5,"cancel_order":true,MARKER:MARKER}}),
            ),
        ],
    );
    let before = read(h.path());
    for mode in ["--json", "--text"] {
        let out = sai(h.path()).args([mode, "logs", "tail"]).output().unwrap();
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(!text.contains(MARKER), "{text}");
    }
    let row = cli(h.path(), &["logs", "tail", "--surface", "cli", "-n", "1"]);
    assert_eq!(row["endpoint"], "https://example.invalid");
    assert_eq!(row["error"], "[redacted]");
    assert_eq!(read(h.path()), before);
}

#[test]
fn command_logs() {
    let h = tempdir().unwrap();
    let config = h.path().join("config.toml");
    for enabled in ["false", "true ", "false", "true "] {
        fs::write(&config, format!("[logs]\nenabled={enabled}\n")).unwrap();
        let out = sai(h.path())
            .env_remove("SAI_LOG")
            .args(["config", "get", "logs.enabled"])
            .output()
            .unwrap();
        assert!(out.status.success());
    }
    let rows = read(h.path());
    assert_eq!(rows.len(), 4);
    for pair in rows.chunks_exact(2) {
        assert_eq!(pair[0]["event"], "command.start");
        assert_eq!(pair[1]["event"], "command.end");
        assert_eq!(pair[0]["commandId"], pair[1]["commandId"]);
        assert_eq!(pair[1]["exitCode"], 0);
        assert!(pair[1]["durationMs"].is_number());
        assert!(
            h.path()
                .join(format!(
                    "logs/cli-{}.jsonl",
                    &pair[0]["ts"].as_str().unwrap()[..10]
                ))
                .exists()
        );
    }
}

#[test]
fn run_pages_after_byte_limit() {
    let h = tempdir().unwrap();
    let first = event(
        "keeper.request",
        1,
        json!({"operation":"prices","durationMs":7}),
    );
    seed(h.path(), [first]);
    let later = event(
        "keeper.request",
        2,
        json!({"ts":"2026-11-23T00:00:00.002Z","extra":"x".repeat(12000)}),
    );
    let path = h.path().join("logs/cli-2026-11-23.jsonl");
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    let line = format!("{later}\n");
    for _ in 0..1400 {
        file.write_all(line.as_bytes()).unwrap();
    }
    for stats in [false, true] {
        let page = |before| {
            if stats {
                query::stats(h.path(), None, Some(before)).unwrap()
            } else {
                query::run(h.path(), RUN, Some(before), |_| false).unwrap()
            }
        };
        let empty = page("2026-11-23T00:00:00.001Z");
        assert_eq!(empty["truncated"], true);
        let next = page(empty["nextBefore"].as_str().unwrap());
        assert!(next.get("nextBefore").is_none());
        if stats {
            assert_eq!(empty["keeper"], json!({}));
            assert_eq!(next["keeper"]["prices"]["count"], 1);
        } else {
            assert!(seq(&empty).is_empty());
            assert_eq!(seq(&next), [1]);
        }
    }
}

#[test]
fn intent_pages_after_scan_limit() {
    let h = tempdir().unwrap();
    seed(
        h.path(),
        [event(
            "command.start",
            1,
            json!({"commandId":"3c".repeat(16)}),
        )],
    );
    let padding = event("command.end", 2, json!({"runId":"2b".repeat(16)}));
    let path = h.path().join("logs/cli-2026-11-23.jsonl");
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(format!("{padding}\n").repeat(20001).as_bytes())
        .unwrap();
    writeln!(file, "{}", anchor(3)).unwrap();
    let first = cli(h.path(), &["logs", "intent", KEY, "--offline"]);
    assert_eq!(first["truncated"], true);
    let second = cli(
        h.path(),
        &[
            "logs",
            "intent",
            KEY,
            "--offline",
            "--before",
            first["nextBefore"].as_str().unwrap(),
        ],
    );
    assert_eq!([seq(&second), seq(&first)].concat(), [1, 3]);
    assert!(second.get("nextBefore").is_none());
}

#[test]
fn stats_percentiles() {
    let h = tempdir().unwrap();
    seed(
        h.path(),
        (1..=20).map(|i| {
            event(
                "keeper.request",
                i,
                json!({"operation":"intents","durationMs":i}),
            )
        }),
    );
    seed(
        h.path(),
        [
            event(
                "keeper.request",
                21,
                json!({"operation":"positions","durationMs":3,"code":"KEEPER_ERROR"}),
            ),
            event("command.end", 22, json!({"code":"KEEPER_ERROR"})),
            event("log.dropped", 23, json!({"count":5})),
        ],
    );
    let report = cli(h.path(), &["logs", "stats"]);
    assert_eq!(
        report["keeper"]["intents"],
        json!({"count":20,"p50Ms":10,"p95Ms":19})
    );
    assert_eq!(report["errors"]["KEEPER_ERROR"], 2);
    assert_eq!(report["gaps"][0]["count"], 5);
    let text = sai(h.path())
        .args(["--text", "logs", "stats"])
        .output()
        .unwrap();
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("p95 (ms)") && text.contains("KEEPER_ERROR") && text.contains("count=5"));
}

#[test]
fn writer_queue() {
    use sai_core::{
        log::{Field, Level, LogWriter, Surface},
        settings::Environment,
    };
    use std::time::Duration;
    let h = tempdir().unwrap();
    let logs = h.path().join("logs");
    fs::create_dir(&logs).unwrap();
    let lock = fs::File::create(logs.join(".endpoint-key.lock")).unwrap();
    lock.lock().unwrap();
    let logger = LogWriter::start_command(Environment::new(h.path().into(), |_| None)).unwrap();
    // The first event needs the locked endpoint key. The producer must still return.
    logger.event(
        Surface::Cli,
        "keeper.request",
        Level::Info,
        [("endpoint", Field::Endpoint(ENDPOINT.into()))],
    );
    for _ in 0..2200 {
        logger.event(Surface::Cli, "command.end", Level::Info, []);
    }
    assert!(!logger.finish(Duration::ZERO));
    drop(lock);
    assert!(logger.finish(Duration::from_secs(3)));
    let rows = read(h.path());
    let gaps: Vec<_> = rows
        .iter()
        .filter(|r| r["event"] == "log.dropped")
        .collect();
    assert_eq!(gaps.len(), 1);
    let lost = gaps[0]["count"].as_u64().unwrap() as usize;
    assert!(lost > 0);
    assert_eq!(rows.len() - 1 + lost, 2201);
}

fn mcp_row(name: &str, seq: u32, fields: Value) -> Value {
    let mut row = event(name, seq, json!({"surface":"mcp"}));
    row.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    row
}

/// One intent's rows from 0.4.1, which named a tool per action and wrote no
/// operation, then from 0.5.0.
fn both_versions() -> Vec<Value> {
    let evidence = |tool: &str, call: &str| json!({"tool":tool,"callId":call,"intentKey":KEY,"addr":ADDR,"endpointId":format!("h1_{}","5e".repeat(32)),"status":"pending"});
    let new = "5f5f5f5f5f5f";
    vec![
        mcp_row(
            "mcp.tool_call",
            1,
            json!({"tool":"trade_leverage","callId":CALL,"arguments":{"trade_id":7,"leverage":"[redacted]"}}),
        ),
        mcp_row("intent.status", 2, evidence("trade_leverage", CALL)),
        mcp_row(
            "keeper.request",
            3,
            json!({"tool":"trade_leverage","callId":CALL,"operation":"submit","durationMs":5}),
        ),
        mcp_row(
            "mcp.tool_result",
            4,
            json!({"tool":"trade_leverage","callId":CALL,"ok":true,"durationMs":900}),
        ),
        mcp_row(
            "mcp.tool_call",
            5,
            json!({"tool":"trade_adjust","callId":new,"operation":"trade_leverage","arguments":{"action":"[redacted]","trade_id":7}}),
        ),
        mcp_row("intent.status", 6, evidence("trade_adjust", new)),
        mcp_row(
            "keeper.request",
            7,
            json!({"tool":"trade_adjust","callId":new,"operation":"submit","durationMs":9}),
        ),
        mcp_row(
            "mcp.tool_result",
            8,
            json!({"tool":"trade_adjust","callId":new,"operation":"trade_leverage","ok":true,"durationMs":900}),
        ),
    ]
}

#[test]
fn logs_from_both_mcp_versions_read_together() {
    let h = tempdir().unwrap();
    seed(h.path(), both_versions());

    let trail = cli(h.path(), &["logs", "intent", KEY, "--offline"]);
    assert_eq!(seq(&trail), (1..=8).collect::<Vec<_>>());
    let run = cli(h.path(), &["logs", "run", RUN]);
    for report in [&trail, &run] {
        let operations: Vec<_> = report["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["operation"].as_str())
            .collect();
        let action = Some("trade_leverage");
        let submit = Some("submit");
        assert_eq!(
            operations,
            [None, None, submit, None, action, None, submit, action]
        );
    }

    let stats = cli(h.path(), &["logs", "stats"]);
    assert_eq!(
        stats["keeper"],
        json!({"submit":{"count":2,"p50Ms":5,"p95Ms":9}})
    );

    let out = sai(h.path())
        .args(["--json", "logs", "tail", "--event", "mcp.tool_call"])
        .output()
        .unwrap();
    let arguments: Vec<_> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["arguments"].clone())
        .collect();
    assert_eq!(
        arguments,
        [
            json!({"trade_id":7,"leverage":"[redacted]"}),
            json!({"action":"[redacted]","trade_id":7}),
        ]
    );
}

#[test]
fn trails_show_only_known_operations() {
    let h = tempdir().unwrap();
    let operations = [
        ("mcp.tool_call", "preview_cancel", true),
        ("mcp.tool_result", "market_prices", true),
        ("mcp.tool_call", MARKER, false),
        // A tool name that is not an operation.
        ("mcp.tool_call", "trade_adjust", false),
        ("mcp.tool_result", "submit", false),
        ("keeper.request", "submit", true),
        ("keeper.request", "market_prices", false),
    ];
    seed(
        h.path(),
        (1..)
            .zip(operations)
            .map(|(seq, (name, operation, _))| mcp_row(name, seq, json!({"operation":operation}))),
    );
    let report = cli(h.path(), &["logs", "run", RUN]);
    let rows = report["events"].as_array().unwrap();
    assert_eq!(rows.len(), operations.len());
    for (row, (name, operation, shown)) in rows.iter().zip(operations) {
        assert_eq!(
            row["operation"].as_str(),
            shown.then_some(operation),
            "{name}"
        );
    }
}

#[test]
fn trails_skip_rows_from_reading_a_trail() {
    let h = tempdir().unwrap();
    let mut rows = both_versions();
    for (seq, reader) in [
        (9, json!({"tool":"logs_intent","callId":"6a6a6a6a6a6a"})),
        (
            10,
            json!({"tool":"intent_status","callId":"7b7b7b7b7b7b","operation":"logs_intent"}),
        ),
    ] {
        // The server writes no intentKey on these rows, so they cannot join a
        // trail anyway. Add one by hand to test the filter itself.
        let mut row = rows[1].clone();
        row["event"] = json!("mcp.tool_result");
        row["seq"] = json!(seq);
        row.as_object_mut()
            .unwrap()
            .extend(reader.as_object().unwrap().clone());
        rows.push(row);
    }
    seed(h.path(), rows);
    let trail = cli(h.path(), &["logs", "intent", KEY, "--offline"]);
    assert_eq!(seq(&trail), (1..=8).collect::<Vec<_>>());
}

#[test]
fn reading_a_trail_twice_adds_nothing_to_it() {
    use std::io::{BufRead, BufReader};
    let h = tempdir().unwrap();
    seed(h.path(), both_versions());
    let mut child = sai(h.path())
        .env_remove("SAI_LOG")
        // Keep the seeded day, however old it is.
        .env("SAI_LOG_KEEP_DAYS", "36500")
        .args(["mcp", "serve"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut request = |id: u32, method: &str, params: Value| {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
        let reply: Value = serde_json::from_str(&output.next().unwrap().unwrap()).unwrap();
        assert_eq!(reply["id"], id);
        if id == 1 {
            writeln!(
                input,
                r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
            )
            .unwrap();
        }
        reply["result"]["structuredContent"].clone()
    };
    request(
        1,
        "initialize",
        json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"log-test","version":"1"}}),
    );
    let read = json!({"name":"intent_status","arguments":{"view":"log","key":KEY,"offline":true}});
    let first = request(2, "tools/call", read.clone());
    assert_eq!(seq(&first), (1..=8).collect::<Vec<_>>());
    for id in [3, 4] {
        assert_eq!(request(id, "tools/call", read.clone()), first);
    }
    drop(input);
    assert!(child.wait().unwrap().success());
    let calls = self::read(h.path())
        .into_iter()
        .filter(|row| row["event"] == "mcp.tool_call" && row["operation"] == "logs_intent")
        .count();
    assert_eq!(calls, 3);
    assert_eq!(cli(h.path(), &["logs", "intent", KEY, "--offline"]), first);
}
