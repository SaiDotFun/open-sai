use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Output, Stdio},
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio_tungstenite::{accept_async, tungstenite::Message};

fn sai(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sai"));
    command.env("SAI_HOME", home);
    for name in [
        "SAI_ENDPOINT",
        "SAI_WS_ENDPOINT",
        "SAI_LCD_ENDPOINT",
        "SAI_UPDATE_AUTO",
        "SAI_LOG",
        "SAI_LOG_KEEP_DAYS",
    ] {
        command.env_remove(name);
    }
    command
}

fn read_json(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn registration_error(home: &Path, bin: &Path) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_sai"))
        .env_clear()
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("SAI_HOME", home.join(".sai"))
        .env("PATH", bin)
        .current_dir(home)
        .args(["--json", "mcp", "install", "cursor"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let error = &serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"];
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("https://github.com/SaiDotFun/open-sai#install-or-update"),
        "{message}"
    );
    assert!(
        message.contains("stable `sai` launcher on PATH"),
        "{message}"
    );
    assert!(!message.contains("uv tool install"), "{message}");
    message.to_owned()
}

#[test]
fn mcp_install_guides_users_without_a_launcher_on_path() {
    let home = tempdir().unwrap();
    let message = registration_error(home.path(), home.path());
    assert!(message.contains("No `sai` on PATH"));
    assert!(message.contains("after `--`"));
}

#[test]
fn mcp_install_guides_users_with_a_cached_launcher() {
    let home = tempdir().unwrap();
    let bin = home.path().join(".cache/uv/bin");
    fs::create_dir_all(&bin).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_sai"), bin.join("sai")).unwrap();
    #[cfg(windows)]
    fs::write(bin.join("sai.exe"), []).unwrap();
    let message = registration_error(home.path(), &bin);
    assert!(message.contains("inside the uv cache"));
}

#[cfg(unix)]
#[test]
fn cursor_registration_keeps_client_config_mode() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempdir().unwrap();
    let cursor = home.path().join(".cursor");
    fs::create_dir(&cursor).unwrap();
    let config = cursor.join("mcp.json");
    let original = json!({"mcpServers": {"other": {"command": "example"}}});
    fs::write(&config, original.to_string()).unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o640)).unwrap();
    for action in ["install", "uninstall"] {
        let mut command = sai(&home.path().join(".sai"));
        command
            .env("HOME", home.path())
            .current_dir(home.path())
            .args(["mcp", action, "cursor"]);
        if action == "install" {
            command.args(["--", env!("CARGO_BIN_EXE_sai"), "mcp", "serve"]);
        }
        let report = command.output().unwrap();
        assert!(report.status.success(), "{report:?}");
        assert_eq!(
            fs::metadata(&config).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(config).unwrap()).unwrap(),
        original
    );
}

#[test]
fn skill_source_links_to_pinned_and_latest_pages() {
    let root = tempdir().unwrap();
    let output = sai(root.path())
        .env("XDG_CACHE_HOME", root.path())
        .args(["skill", "source", "--json"])
        .output()
        .unwrap();
    let report = read_json(&output);
    let commit = report["source"]["commit"].as_str().unwrap();
    let repo = "https://github.com/Unique-Divine/jiyuu";
    let child_pages = report["pages"].as_array().unwrap();
    for (version, reference) in [("pinned", commit), ("latest", "main")] {
        let links = &report["urls"][version];
        let folder = format!("{repo}/tree/{reference}/ai-skills/sai");
        assert_eq!(links["folder"], folder);
        assert_eq!(
            links["pages"].as_object().unwrap().len(),
            child_pages.len() + 1
        );
        let pages = std::iter::once("SKILL.md".into()).chain(
            child_pages
                .iter()
                .map(|name| format!("{}.md", name.as_str().unwrap())),
        );
        for page in pages {
            assert_eq!(
                links["pages"][&page],
                format!("{repo}/blob/{reference}/ai-skills/sai/{page}")
            );
        }
        let text = sai(root.path())
            .env("XDG_CACHE_HOME", root.path())
            .args(["skill", "source"])
            .output()
            .unwrap();
        assert!(text.status.success());
        let text = String::from_utf8(text.stdout).unwrap();
        assert!(text.contains(&folder));
        assert!(text.contains(links["pages"]["references/contracts.md"].as_str().unwrap()));
    }
}

#[test]
fn skill_help_and_offline_show() {
    let root = tempdir().unwrap();
    for command in ["show", "install"] {
        let output = sai(root.path())
            .args(["skill", command, "--help"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains("--ref REF")
        );
    }
    let output = sai(root.path())
        .args(["skill", "show", "--page", "contracts"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        output.stdout,
        include_bytes!("../../skills/sai/references/contracts.md")
    );
}

#[test]
fn invalid_paper_settings_are_isolated_from_other_commands_and_logging() {
    let home = tempdir().unwrap();
    let path = home.path();
    fs::write(
        path.join("config.toml"),
        "[keeper]\nendpoint = \"https://example.invalid/query\"\n[paper]\nengine_idle_minutes = 0\n",
    )
    .unwrap();
    let output = sai(path)
        .args(["--json", "config", "get", "keeper.endpoint"])
        .output()
        .unwrap();
    assert_eq!(read_json(&output)["value"], "https://example.invalid/query");
    let logs = fs::read_dir(path.join("logs")).unwrap();
    assert!(logs.filter_map(Result::ok).any(|entry| {
        entry.file_name().to_string_lossy().starts_with("cli-")
            && fs::read_to_string(entry.path())
                .unwrap()
                .contains("\"command\":\"config get\"")
    }));
    for args in [
        &["paper", "init"][..],
        &["config", "get", "paper.engine_idle_minutes"],
    ] {
        let output = sai(path).arg("--json").args(args).output().unwrap();
        assert!(!output.status.success());
        let error: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains("paper.engine_idle_minutes")
        );
    }
    assert!(!path.join("paper").exists());
}

#[test]
fn prints_workspace_version_without_reading_config() {
    let root = tempdir().unwrap();
    fs::write(root.path().join("config.toml"), "invalid TOML").unwrap();
    for args in [&["--version"][..], &["--json", "--version"]] {
        let output = sai(root.path()).args(args).output().unwrap();
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("sai {}\n", env!("CARGO_PKG_VERSION"))
        );
    }
    assert!(!root.path().join("logs").exists());
}

#[test]
fn lists_values_and_sources_with_redacted_urls_and_unknown_key_warnings() {
    let root = tempdir().unwrap();
    let path = root.path().join("config.toml");
    let contents = "[keeper]\nendpoint = \"https://who:fixture@EXAMPLE.invalid:443/query?token=fixture\"\nfuture_setting = 1\n[update]\nauto = false\n";
    fs::write(&path, contents).unwrap();
    let lcd_origin = "https://lcd.example:8443";
    let lcd = format!("{lcd_origin}/fixture-lcd-path?key=fixture-lcd-query");
    let output = sai(root.path())
        .args(["--lcd-endpoint", &lcd, "--json", "config", "list"])
        .output()
        .unwrap();
    let result = read_json(&output);
    assert_eq!(result["path"], json!(path));
    assert_eq!(
        result["settings"]["keeper.endpoint"],
        json!({
            "value": "https://example.invalid:443",
            "source": "file",
            "env": "SAI_ENDPOINT",
            "default": "https://sai-keeper.nibiru.fi",
        })
    );
    assert_eq!(
        result["settings"]["keeper.ws_endpoint"]["value"],
        "wss://example.invalid:443"
    );
    assert_eq!(
        result["settings"]["keeper.ws_endpoint"]["source"],
        "derived"
    );
    assert_eq!(result["settings"]["update.auto"]["value"], false);
    assert_eq!(result["settings"]["logs.keep_days"]["value"], 14);
    assert_eq!(result["settings"]["lcd.endpoint"]["value"], lcd_origin);
    assert_eq!(result["settings"]["lcd.endpoint"]["source"], "flag");
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("ignoring unknown setting 'keeper.future_setting'")
    );
    assert_eq!(fs::read_to_string(path).unwrap(), contents);

    let logs: String = fs::read_dir(root.path().join("logs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "jsonl")
        })
        .map(|path| fs::read_to_string(path).unwrap())
        .collect();
    assert!(logs.contains(r#""--lcd-endpoint","[redacted]""#));
    for secret in ["fixture-lcd-path", "fixture-lcd-query"] {
        assert!(!String::from_utf8_lossy(&output.stdout).contains(secret));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(secret));
        assert!(!logs.contains(secret));
    }
    let exact = sai(root.path())
        .args(["--lcd-endpoint", &lcd, "config", "get", "lcd.endpoint"])
        .output()
        .unwrap();
    assert!(exact.status.success());
    assert_eq!(String::from_utf8(exact.stdout).unwrap(), format!("{lcd}\n"));
}

#[test]
fn config_set_acknowledges_only_the_endpoint_origin() {
    for (key, scheme) in [
        ("lcd.endpoint", "https"),
        ("keeper.endpoint", "https"),
        ("keeper.ws_endpoint", "wss"),
    ] {
        let root = tempdir().unwrap();
        let origin = format!("{scheme}://provider.example:8443");
        let endpoint = format!("{origin}/fixture-private-path?key=fixture-private-query");
        let set = sai(root.path())
            .args(["--json", "config", "set", key, &endpoint])
            .output()
            .unwrap();
        assert_eq!(read_json(&set)["value"], origin);
        for secret in ["fixture-private-path", "fixture-private-query"] {
            assert!(!String::from_utf8_lossy(&set.stdout).contains(secret));
            assert!(!String::from_utf8_lossy(&set.stderr).contains(secret));
        }
        let get = sai(root.path())
            .args(["config", "get", key])
            .output()
            .unwrap();
        assert_eq!(get.stdout, format!("{endpoint}\n").as_bytes());
        assert!(get.status.success());
    }
}

#[test]
fn config_list_shows_idna_origin_for_internationalized_lcd() {
    for (host, ascii_host) in [
        ("bücher.example", "xn--bcher-kva.example"),
        ("faß.example", "xn--fa-hia.example"),
    ] {
        let root = tempdir().unwrap();
        let endpoint =
            format!("https://{host}:8443/fixture-private-path?key=fixture-private-query");
        let set = sai(root.path())
            .args(["config", "set", "lcd.endpoint", &endpoint])
            .output()
            .unwrap();
        assert!(set.status.success());
        let expected = format!("https://{ascii_host}:8443");
        let listed = sai(root.path())
            .args(["--json", "config", "list"])
            .output()
            .unwrap();
        assert_eq!(
            read_json(&listed)["settings"]["lcd.endpoint"]["value"],
            expected
        );
        let get = sai(root.path())
            .args(["config", "get", "lcd.endpoint"])
            .output()
            .unwrap();
        assert_eq!(get.stdout, format!("{endpoint}\n").as_bytes());
        assert!(get.status.success());
    }
}

#[test]
fn missing_relative_config_leaves_home_absent_with_logging_disabled() {
    let root = tempdir().unwrap();
    let output = sai(Path::new("relative-home"))
        .current_dir(root.path())
        .env("SAI_LOG", "off")
        .args(["--json", "config", "list"])
        .output()
        .unwrap();
    let result = read_json(&output);
    assert_eq!(result["path"], "relative-home/config.toml");
    assert_eq!(result["settings"]["keeper.endpoint"]["source"], "default");
    assert!(!root.path().join("relative-home").exists());
}

#[test]
fn malformed_config_fails_without_echoing_file_contents_or_logging() {
    let root = tempdir().unwrap();
    let path = root.path().join("config.toml");
    fs::write(&path, "[keeper]\nendpoint = fixture_secret\n").unwrap();
    let output = sai(root.path())
        .args(["--json", "config", "list"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stderr.is_empty());
    let error = &serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"];
    assert_eq!(error["code"], "INVALID_REQUEST");
    let message = error["message"].as_str().unwrap();
    assert!(message.starts_with(&format!("Cannot parse {}:", path.display())));
    assert!(!message.contains("fixture_secret"));
    assert!(!root.path().join("logs").exists());
}

#[test]
fn get_set_and_unset_use_click_envelopes_and_text() {
    let root = tempdir().unwrap();
    let path = root.path().join("config.toml");
    let output = sai(root.path())
        .env("SAI_UPDATE_AUTO", "yes")
        .args(["--json", "config", "set", "update.auto", "off"])
        .output()
        .unwrap();
    assert_eq!(
        read_json(&output),
        json!({"key": "update.auto", "value": false, "path": path})
    );
    assert_eq!(
        output.stderr,
        b"Warning: SAI_UPDATE_AUTO is set and overrides update.auto in the file\n"
    );

    let output = sai(root.path())
        .args(["config", "get", "update.auto"])
        .output()
        .unwrap();
    assert_eq!(output.stdout, b"false\n");
    let output = sai(root.path())
        .args(["--json", "config", "unset", "update.auto"])
        .output()
        .unwrap();
    assert_eq!(
        read_json(&output),
        json!({"key": "update.auto", "removed": true, "path": path})
    );
    let output = sai(root.path())
        .args(["--text", "config", "unset", "update.auto"])
        .output()
        .unwrap();
    assert_eq!(
        output.stdout,
        format!("Already unset: update.auto in {}\n", path.display()).as_bytes()
    );
}

#[test]
fn invalid_value_and_unknown_key_are_usage_errors() {
    let root = tempdir().unwrap();
    for args in [
        &["--text", "config", "set", "logs.keep_days", "0"][..],
        &["config", "get", "fixture.unknown"],
    ] {
        let output = sai(root.path()).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.starts_with("Usage: sai config "));
        assert!(stderr.contains("Valid keys: keeper.endpoint, keeper.ws_endpoint"));
    }
    assert!(!root.path().join("config.toml").exists());
    assert!(!root.path().join(".config.lock").exists());
}

fn logs(home: &Path) -> Vec<Value> {
    let path = fs::read_dir(home.join("logs"))
        .unwrap()
        .flatten()
        .find(|entry| entry.file_name().to_string_lossy().ends_with(".jsonl"))
        .unwrap()
        .path();
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[cfg(unix)]
#[test]
fn command_logs_scrub_argv_and_record_exit_errors() {
    let root = tempdir().unwrap();
    let args = [
        "--endpoint=https://user:pw@keeper.example:443/private?q=hidden#also",
        "config",
        "set",
        "logs.keep_days",
        "0",
    ];
    let output = sai(root.path()).args(args).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"]["code"],
        "INVALID_REQUEST"
    );
    let events = logs(root.path());
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["event"], "command.start");
    assert_eq!(events[0]["command"], "config set");
    assert_eq!(events[0]["argv"][0], "--endpoint=[redacted]");
    assert_eq!(events[1]["event"], "command.end");
    assert_eq!(events[1]["level"], "warn");
    assert_eq!(events[1]["exitCode"], 2);
    assert_eq!(events[1]["seq"], 2);
    assert_eq!(events[0]["runId"], events[1]["runId"]);
    assert_eq!(events[1]["error"], "[redacted]");
}

#[cfg(unix)]
#[test]
fn multiple_processes_append_whole_json_lines() {
    let root = tempdir().unwrap();
    let children: Vec<_> = (0..8)
        .map(|_| {
            sai(root.path())
                .args(["config", "get", "logs.enabled"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }

    let events = logs(root.path());
    assert_eq!(events.len(), 16);
    let mut by_run = std::collections::BTreeMap::<&str, Vec<u64>>::new();
    for event in &events {
        let run = event["runId"].as_str().unwrap();
        by_run
            .entry(run)
            .or_default()
            .push(event["seq"].as_u64().unwrap());
    }
    assert_eq!(by_run.len(), 8);
    assert!(by_run.values().all(|seqs| seqs == &[1, 2]));
}

#[cfg(unix)]
#[test]
fn inaccessible_logs_do_not_change_command_output() {
    use std::os::unix::fs::symlink;

    let root = tempdir().unwrap();
    let external = tempdir().unwrap();
    symlink(external.path(), root.path().join("logs")).unwrap();
    let output = sai(root.path())
        .args(["config", "get", "logs.enabled"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"true\n");
    assert!(output.stderr.is_empty());
    assert_eq!(fs::read_dir(external.path()).unwrap().count(), 0);
}

#[test]
fn multiline_inline_table_is_invalid_in_toml_1_0() {
    let home = tempdir().unwrap();
    let path = home.path().join("config.toml");
    fs::write(
        &path,
        include_str!("fixtures/config-multiline-inline-table.toml"),
    )
    .unwrap();
    let output = sai(home.path())
        .args(["--json", "config", "list"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stderr.is_empty());
    let error = &serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"];
    assert_eq!(error["code"], "INVALID_REQUEST");
    assert!(error["message"].as_str().unwrap().contains("Cannot parse"));
}

#[test]
fn oversized_unknown_integers_do_not_hide_known_keys() {
    let home = tempdir().unwrap();
    let path = home.path().join("config.toml");
    let contents = include_str!("fixtures/config-oversized-unknown-integer.toml");
    fs::write(&path, contents).unwrap();
    let output = sai(home.path())
        .args(["--json", "config", "list"])
        .output()
        .unwrap();
    assert_eq!(
        read_json(&output)["settings"]["update.auto"]["source"],
        "file"
    );
    assert_eq!(fs::read_to_string(path).unwrap(), contents);
}

#[test]
fn config_accepts_the_last_root_flag_value() {
    let home = tempdir().unwrap();
    let output = sai(home.path())
        .args([
            "--endpoint",
            "https://first.example",
            "--endpoint=https://last.example",
            "config",
            "get",
            "keeper.endpoint",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"https://last.example\n");
    assert!(output.stderr.is_empty());
}

#[test]
fn nested_cli_usage_stays_on_stderr() {
    let home = tempdir().unwrap();
    let output = sai(home.path())
        .args(["--text", "config", "list", "extra", "second"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(output.stderr, b"Usage: sai config list [OPTIONS]\nTry 'sai config list --help' for help.\n\nError: Got unexpected extra arguments.\n");
}

#[cfg(unix)]
#[test]
fn json_config_escapes_non_utf8_home_bytes_like_python() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let temp = tempdir().unwrap();
    let home = temp
        .path()
        .join(OsStr::from_bytes(b"home-\xff-\xe2\x82-\xc3\xa9-\"-\\"));
    let suffix = r#"home-\udcff-\udce2\udc82-\u00e9-\"-\\/config.toml"#;
    for (command, args) in [
        ("set", &["update.auto", "false"][..]),
        ("list", &[][..]),
        ("unset", &["update.auto"][..]),
    ] {
        let output = sai(&home)
            .env("SAI_LOG", "0")
            .args(["--json", "config", command])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty());
        let expected = format!("\"path\": \"{}/{suffix}\"", temp.path().display());
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains(&expected)
        );
        let config = fs::read_to_string(home.join("config.toml")).unwrap();
        assert_eq!(
            config.lines().any(|line| line == "auto = false"),
            command != "unset"
        );
    }
}

#[cfg(unix)]
#[test]
fn undecodable_environment_values_keep_their_precedence() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let root = tempdir().unwrap();
    let fixture = OsStr::from_bytes(b"\xff");
    let output = sai(root.path())
        .env("SAI_ENDPOINT", fixture)
        .env("SAI_LOG", "0")
        .args(["config", "get", "keeper.endpoint"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(output.stderr, b"Error: SAI_ENDPOINT: Invalid value for keeper.endpoint: expected a URL starting with https:// or http://\n");

    let output = sai(root.path())
        .env("SAI_ENDPOINT", fixture)
        .env("SAI_LOG", fixture)
        .args([
            "--endpoint",
            "https://flag.example",
            "--json",
            "config",
            "list",
        ])
        .output()
        .unwrap();
    let result = read_json(&output);
    assert_eq!(result["settings"]["keeper.endpoint"]["source"], "flag");
    assert_eq!(result["settings"]["logs.enabled"]["value"], false);
    assert_eq!(result["settings"]["logs.enabled"]["source"], "invalid");
    assert_eq!(
        output.stderr,
        b"SAI_LOG: invalid value for logs.enabled; logging is off until it is fixed\n",
    );
    assert!(!root.path().join("logs").exists());
}

#[test]
fn invalid_environment_settings_never_echo_values_to_stderr() {
    let home = tempdir().unwrap();
    let invalid = "not-a-setting-value-private-fixture";
    let cases = [
        (
            "SAI_ENDPOINT",
            "keeper.endpoint",
            "a URL starting with https:// or http://",
            2,
        ),
        (
            "SAI_WS_ENDPOINT",
            "keeper.ws_endpoint",
            "a URL starting with wss:// or ws://",
            2,
        ),
        (
            "SAI_LCD_ENDPOINT",
            "lcd.endpoint",
            "a URL starting with https:// or http://",
            2,
        ),
        ("SAI_UPDATE_AUTO", "update.auto", "true or false", 2),
        (
            "SAI_LOG",
            "logs.enabled",
            "true, false, yes, no, on, off, 1, or 0",
            0,
        ),
        (
            "SAI_LOG_KEEP_DAYS",
            "logs.keep_days",
            "a whole number, 1 or more",
            0,
        ),
    ];
    for (variable, key, expected, exit_code) in cases {
        let output = sai(home.path())
            .env(variable, invalid)
            .args(["config", "get", key])
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(exit_code), "{variable}");
        assert!(!stderr.contains(invalid), "{variable} echoed its value");
        assert!(
            stderr.contains(&format!(
                "{variable}: Invalid value for {key}: expected {expected}"
            )),
            "{stderr}"
        );
    }
}

#[test]
fn rejects_malformed_bracketed_authorities_before_writing() {
    let root = tempdir().unwrap();
    for authority in ["[::1]suffix", "prefix[::1]", "[::1]]", "[::1%zone%foo]"] {
        let endpoint = format!("https://{authority}/path");
        let output = sai(root.path())
            .env("SAI_LOG", "0")
            .args(["--text", "config", "set", "keeper.endpoint", &endpoint])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty());
        assert!(!root.path().join("config.toml").exists());
        assert!(!root.path().join(".config.lock").exists());
    }

    let output = sai(root.path())
        .args([
            "--endpoint",
            "https://user:pw@[::1]:8443/path",
            "config",
            "get",
            "keeper.ws_endpoint",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"wss://user:pw@[::1]:8443/path\n");
}

#[test]
fn repeating_the_key_reports_only_the_extra_operand() {
    let root = tempdir().unwrap();
    let output = sai(root.path())
        .args([
            "--endpoint",
            "get",
            "config",
            "get",
            "logs.enabled",
            "logs.enabled",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        b"Usage: sai config get [OPTIONS] KEY\nTry 'sai config get --help' for help.\n\nError: Got unexpected extra arguments.\n",
    );
    let events = logs(root.path());
    assert_eq!(events[1]["error"], "[redacted]");
}

#[test]
fn usage_errors_keep_json_at_every_supported_option_position() {
    let home = tempdir().unwrap();
    for args in [
        ["--json", "intent", "status"],
        ["intent", "--json", "status"],
        ["intent", "status", "--json"],
        ["--json", "auth", "use"],
    ] {
        let output = sai(home.path()).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stderr.is_empty());
        let body: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(body["error"]["code"], "INVALID_REQUEST");
        assert_eq!(body["error"]["message"], "Missing argument 'ADDR'.");
    }
    let output = sai(home.path())
        .args(["--text", "intent", "status", "--", "--json", "extra"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}

#[test]
fn command_formats_apply_to_success_and_failures() {
    let home = tempdir().unwrap();
    let run = |args: &[&str]| sai(home.path()).args(args).output().unwrap();
    let default = run(&["config", "list", "--paper"]);
    assert_eq!(
        read_json(&default)["settings"]["paper.capital_usd"]["value"],
        10000
    );
    assert_eq!(
        default.stdout,
        run(&["--json", "config", "list", "--paper"]).stdout
    );
    assert!(
        run(&["config", "list", "--text", "--paper"])
            .stdout
            .starts_with(b"# ")
    );
    assert!(
        String::from_utf8(run(&["config", "list", "--help"]).stdout)
            .unwrap()
            .contains("--paper")
    );

    for args in [
        &["account", "overview", "--invalid"][..],
        &["account", "overview", "--json", "--invalid"],
        &["account", "history"],
        &["--json", "config", "list", "--text"],
        &["--json", "logs", "tail", "-n", "0"],
    ] {
        let output = run(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stderr.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"]["code"],
            "INVALID_REQUEST"
        );
    }

    for flags in [&[][..], &["--json"], &["--text"]] {
        let output = sai(home.path())
            .args(flags)
            .args(["paper", "fund", "1"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        if flags == ["--text"] {
            assert!(output.stdout.is_empty());
            assert!(output.stderr.starts_with(b"Error: "));
        } else {
            assert!(output.stderr.is_empty());
            assert_eq!(
                serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"]["code"],
                "INVALID_REQUEST"
            );
        }
    }

    let forwarded = sai(home.path())
        .env("HOME", home.path())
        .args(["mcp", "install", "--", "--text"])
        .output()
        .unwrap();
    assert_eq!(forwarded.status.code(), Some(2));
    assert_eq!(
        serde_json::from_slice::<Value>(&forwarded.stdout).unwrap()["error"]["code"],
        "INVALID_REQUEST"
    );
}

#[test]
#[cfg(unix)]
fn update_help_keeps_check_in_the_text_example() {
    let home = tempdir().unwrap();
    let run = |args: &[&str]| sai(home.path()).args(args).output().unwrap();
    let check = run(&["update", "--check", "--help"]);
    assert!(check.status.success());
    let help = String::from_utf8(check.stdout).unwrap();
    assert!(help.contains("`sai --text update --check`"));

    let update = run(&["update", "--help"]);
    assert!(update.status.success());
    let help = String::from_utf8(update.stdout).unwrap();
    assert!(help.contains("Install the latest sai-cli release"));
    assert!(!help.contains("Output defaults to JSON."));
}

#[test]
fn raw_get_and_log_path_stay_shell_values() {
    let home = tempdir().unwrap();
    let run = |args: &[&str]| sai(home.path()).args(args).output().unwrap();
    let url = "https://example.invalid/custom/query";
    assert_eq!(
        run(&["--endpoint", url, "config", "get", "keeper.endpoint"]).stdout,
        format!("{url}\n").as_bytes()
    );
    assert_eq!(
        read_json(&run(&[
            "--json",
            "--endpoint",
            url,
            "config",
            "get",
            "keeper.endpoint"
        ]))["value"],
        url
    );
    assert_eq!(
        run(&["logs", "path"]).stdout,
        format!("{}\n", home.path().join("logs").display()).as_bytes()
    );
    let tail = run(&["logs", "tail"]);
    let json_tail = run(&["--json", "logs", "tail"]);
    assert!(tail.status.success());
    assert!(
        serde_json::from_str::<Value>(
            String::from_utf8_lossy(&tail.stdout)
                .lines()
                .next()
                .unwrap()
        )
        .is_err()
    );
    for line in String::from_utf8_lossy(&json_tail.stdout).lines() {
        assert!(serde_json::from_str::<Value>(line).is_ok());
    }
}

#[test]
fn repl_keeps_legacy_output_and_honors_explicit_json() {
    let home = tempdir().unwrap();
    let mut child = sai(home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"config list\n--json config list\nexit\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("sai ❯ # "));
    let report = stdout
        .lines()
        .find_map(|line| {
            let (_, value) = line.split_once("sai ❯ {")?;
            serde_json::from_str::<Value>(&format!("{{{value}")).ok()
        })
        .unwrap();
    assert!(report["settings"].is_object());
}

#[test]
fn mcp_launcher_preserves_json_rpc_stdout() {
    let home = tempdir().unwrap();
    for flags in [&[][..], &["--json"]] {
        let invalid = sai(home.path())
            .args(flags)
            .args(["mcp", "serve", "--invalid"])
            .output()
            .unwrap();
        assert_eq!(invalid.status.code(), Some(2));
        assert!(invalid.stdout.is_empty());
        assert!(String::from_utf8_lossy(&invalid.stderr).contains("Error: "));

        let mut child = sai(home.path())
            .args(flags)
            .args(["mcp", "serve"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(
            child.stdin.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "sai-cli-test", "version": "1"}
            }})
        )
        .unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut frame = String::new();
        stdout.read_line(&mut frame).unwrap();
        let frame: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(frame["jsonrpc"], "2.0");
        assert_eq!(frame["id"], 1);
        assert!(frame["result"].is_object());
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        assert_eq!(stdout.read_line(&mut String::new()).unwrap(), 0);
    }
    let output = sai(home.path())
        .args(["--text", "mcp", "serve"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

#[tokio::test]
async fn watch_keeps_a_terminal_failure_out_of_stdout() {
    for flags in [&[][..], &["--json"]] {
        let home = tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        // A root probe can arrive just before the real WebSocket upgrade at /.
        let mut probe = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        probe
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let endpoint = format!("ws://{}", listener.local_addr().unwrap());
        let fixture = json!({"data": {"tokenPricesUsd": [{"price": "47660.65"}]}});
        let mut command = tokio::process::Command::from(sai(home.path()));
        command
            .args(flags)
            .args(["watch", "price", "3", "--ws-endpoint", &endpoint]);
        command.kill_on_drop(true);
        let server = async {
            let socket = crate::loopback::accept_async(&listener).await;
            let mut ws = accept_async(socket).await.unwrap();
            assert!(ws.next().await.unwrap().unwrap().is_text());
            ws.send(Message::Text(r#"{"type":"connection_ack"}"#.into()))
                .await
                .unwrap();
            assert!(ws.next().await.unwrap().unwrap().is_text());
            ws.send(Message::Text(
                json!({"type": "next", "id": "1", "payload": fixture})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            ws.send(Message::Text(r#"{"type":"complete","id":"1"}"#.into()))
                .await
                .unwrap();
            while let Some(Ok(message)) = ws.next().await {
                if message.is_close() {
                    break;
                }
            }
        };
        let (output, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(command.output(), server)
        })
        .await
        .unwrap();
        let output = output.unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            fixture
        );
        let stderr = String::from_utf8(output.stderr).unwrap();
        let error: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
        assert_eq!(error["error"]["code"], "STREAM_ERROR");
    }
}

#[path = "../../sai-core/tests/support/loopback.rs"]
mod loopback;
