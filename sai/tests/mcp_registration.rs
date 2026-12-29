#![cfg(unix)]

use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn cursor_install_and_removal_preserve_other_entries_and_hide_arguments() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let project = root.join("project");
    let config = root.join(".cursor/mcp.json");
    fs::create_dir(&project).unwrap();
    fs::create_dir(config.parent().unwrap()).unwrap();
    let bin = env!("CARGO_BIN_EXE_sai");
    let run = |args: &[&str], exit| invoke(root, args, exit);
    let launch = ["--", bin, "mcp", "serve", "--as", "hidden-marker"];
    let install = |args: &[&str]| run(&[&["install", "cursor"][..], args, &launch].concat(), 0);
    assert_eq!(install(&["--dry-run"])["results"][0]["action"], "planned");
    assert!(!config.exists());
    assert_eq!(
        run(&["install", "cursor", "--", "/missing/hidden-marker"], 2)["error"]["code"],
        "INVALID_REQUEST"
    );
    assert!(!config.exists());
    assert_eq!(install(&[])["results"][0]["action"], "added");
    assert_eq!(
        fs::metadata(&config).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let read = || serde_json::from_slice::<Value>(&fs::read(&config).unwrap()).unwrap();
    assert_eq!(
        read()["mcpServers"]["sai"]["args"],
        json!(launch[2..].to_vec())
    );
    assert_eq!(install(&[])["results"][0]["action"], "unchanged");
    let other = json!({"command":"other","env":{"KEY":"hidden-marker"}});
    let mut doc = read();
    doc["mcpServers"]["other"] = other.clone();
    doc["mcpServers"]["sai"]["env"] =
        json!({"SAI_ENDPOINT":"hidden-marker","PRIVATE_KEY":"hidden-marker"});
    fs::write(&config, doc.to_string()).unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o640)).unwrap();
    let report = run(&["list"], 0).to_string();
    assert!(
        report.contains("SAI_ENDPOINT") && !report.contains("PRIVATE_KEY"),
        "{report}"
    );
    run(&["uninstall", "cursor", "--dry-run"], 0);
    assert_eq!(read(), doc);
    run(&["uninstall", "cursor"], 0);
    assert_eq!(read()["mcpServers"], json!({"other":other}));
    assert_eq!(
        fs::metadata(&config).unwrap().permissions().mode() & 0o777,
        0o640
    );
}

fn invoke(root: &std::path::Path, args: &[&str], exit: i32) -> Value {
    let bin = env!("CARGO_BIN_EXE_sai");
    let project = root.join("project");
    let out = Command::new(bin)
        .current_dir(&project)
        .env_clear()
        .env("HOME", root)
        .env("PATH", root)
        .env("CODEX_HOME", root.join(".codex"))
        .env("SAI_HOME", root.join("profile"))
        .env("CI", "1")
        .args(["--json", "mcp"])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(exit), "{out:?}");
    for bytes in [&out.stdout, &out.stderr] {
        assert!(
            !String::from_utf8_lossy(bytes).contains("hidden-marker"),
            "{out:?}"
        );
    }
    serde_json::from_slice::<Value>(&out.stdout).unwrap()
}

#[test]
fn invalid_clients_and_unreadable_files_leave_existing_registrations_alone() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    fs::create_dir(root.join("project")).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_sai"), root.join("sai")).unwrap();
    fs::create_dir(root.join(".cursor")).unwrap();
    let config = root.join(".cursor/mcp.json");
    let original = b"{hidden-marker";
    fs::write(&config, original).unwrap();
    let run = |args: &[&str], code| invoke(root, args, code);
    run(&["install", "unknown"], 2);
    run(&["install", "cursor"], 1);
    run(&["uninstall", "cursor"], 1);
    run(&["install", "codex", "--scope", "project"], 1);
    assert_eq!(fs::read(config).unwrap(), original);
    assert!(!root.join(".codex/config.toml").exists());
}

#[test]
fn claude_conflicts_do_not_expose_or_replace_custom_options() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    fs::create_dir(root.join("project")).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_sai"), root.join("sai")).unwrap();
    std::os::unix::fs::symlink("/bin/false", root.join("claude")).unwrap();
    let config = root.join(".claude.json");
    for entry in [
        json!({"url":"https://public.invalid/private?token=hidden-marker","headers":{"Authorization":"hidden-marker"}}),
        json!({"command":"custom","args":["hidden-marker"],"env":{"SAI_HOME":"hidden-marker"},"timeout":70}),
    ] {
        let original = json!({"mcpServers":{"sai":entry}}).to_string();
        fs::write(&config, &original).unwrap();
        for args in [
            &["install", "claude", "--dry-run"][..],
            &["install", "claude"],
        ] {
            let report = invoke(root, args, 1);
            assert_eq!(
                report["error"]["details"]["results"][0]["action"], "failed",
                "{report}"
            );
            assert_eq!(fs::read_to_string(&config).unwrap(), original);
        }
    }
}
