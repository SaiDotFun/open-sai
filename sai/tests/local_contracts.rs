#![cfg(unix)]

use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};
use tempfile::tempdir;

#[path = "local_contracts/account.rs"]
mod account;
#[path = "local_contracts/diagnostics.rs"]
mod diagnostics;
#[path = "local_contracts/logs.rs"]
mod logs;
#[path = "local_contracts/shell.rs"]
mod shell;

const ADDR: &str = "0x1212121212121212121212121212121212121212";
const KEY: &str = "20261123T000000000Z_0123456789ABCDEF";
const ENDPOINT: &str = "https://keeper.invalid/query";
const MARKER: &str = "private-fixture-marker";

fn sai(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sai"));
    cmd.env_clear()
        .env("HOME", home)
        .env("SAI_HOME", home)
        .env("CI", "1")
        .env("SAI_UPDATE_AUTO", "0")
        .env("SAI_LOG", "0")
        .current_dir(home);
    cmd
}

fn json_exit(cmd: &mut Command, code: i32) -> Value {
    let result = cmd.output().unwrap();
    assert_eq!(result.status.code(), Some(code), "{cmd:?} {result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    serde_json::from_slice(&result.stdout).unwrap()
}

fn cli(home: &Path, args: &[&str]) -> Value {
    json_exit(sai(home).arg("--json").args(args), 0)
}

#[test]
fn endpoint_validation() {
    let home = tempdir().unwrap();
    let h = home.path();
    for (key, value) in [
        ("keeper.endpoint", "https://example.invalid/#fragment"),
        ("keeper.ws_endpoint", "wss://example.invalid/a path"),
        ("lcd.endpoint", "https://[::1]bad"),
        ("keeper.endpoint", "https://example.invalid:99999"),
        ("keeper.ws_endpoint", "wss://example.invalid/\t"),
    ] {
        let e = json_exit(sai(h).args(["--json", "config", "set", key, value]), 2);
        assert_eq!(e["error"]["code"], "INVALID_REQUEST");
        assert!(!h.join("config.toml").exists());
    }
    for (key, value, origin) in [
        (
            "keeper.endpoint",
            "https://[::1]:8443/query",
            "https://[::1]:8443",
        ),
        (
            "keeper.ws_endpoint",
            "wss://example.invalid/a%20path",
            "wss://example.invalid",
        ),
    ] {
        assert_eq!(cli(h, &["config", "set", key, value])["value"], origin);
        assert_eq!(cli(h, &["config", "get", key])["value"], value);
    }
    fs::write(
        h.join("config.toml"),
        "[keeper]\nendpoint='https://example.invalid/#fragment'\n",
    )
    .unwrap();
    for args in [
        &["market", "list"][..],
        &["account", "overview", "--as", ADDR],
    ] {
        let e = json_exit(sai(h).arg("--json").args(args), 2);
        assert!(
            e["error"]["message"]
                .as_str()
                .unwrap()
                .contains("keeper.endpoint")
        );
    }
}

#[test]
fn usage_and_refusal() {
    let home = tempdir().unwrap();
    for args in [
        "",
        "config set logs.enabled",
        "logs tail -n -1",
        "logs stats --since 0h",
        "logs run process --before bad~cursor",
        "logs tail --surface wrong",
    ] {
        let e = json_exit(
            sai(home.path()).arg("--json").args(args.split_whitespace()),
            2,
        );
        assert_eq!(e["error"]["code"], "INVALID_REQUEST");
    }
    // Keep the port bound without listening so no other process can answer.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let url = format!("http://{}/query", socket.local_addr().unwrap());
    let e = json_exit(
        sai(home.path()).args(["--json", "--endpoint", &url, "market", "list"]),
        4,
    );
    assert_eq!(e["error"]["code"], "NOT_SENT");
}

#[test]
fn rejected_values() {
    let home = tempdir().unwrap();
    let url = format!("https://example.invalid/private?key={MARKER}");
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = socket.local_addr().unwrap();
    for args in [
        "config set logs.enabled",
        "config get",
        "logs tail --surface",
        "logs stats --since",
        "skill show --page",
        "skill source",
        "account balances",
        "account history",
        "watch price",
        "config unset",
        "--invalid",
    ] {
        for mode in ["--json", "--text"] {
            let out = sai(home.path())
                .env("SAI_LOG", "1")
                .env("SAI_WS_ENDPOINT", format!("ws://{addr}"))
                .env("SAI_ENDPOINT", format!("http://{addr}"))
                .env("SAI_LCD_ENDPOINT", format!("http://{addr}"))
                .arg(mode)
                .args(args.split_whitespace())
                .arg(&url)
                .output()
                .unwrap();
            assert!(!out.status.success(), "{args} {out:?}");
            let text = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
            assert!(!text.contains(MARKER), "{args} {text}");
            if args == "skill show --page" {
                assert!(text.contains("Pages: "));
            }
        }
    }
    let rows = logs::read(home.path());
    assert!(!rows.is_empty());
    assert!(!json!(rows).to_string().contains(MARKER));
}

#[path = "../../sai-core/tests/support/loopback.rs"]
mod loopback;
