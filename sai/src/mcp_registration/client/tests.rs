use std::cell::RefCell;

use serde_json::json;

use super::*;

thread_local! {
    pub(in crate::mcp_registration) static SAVE_BEFORE_PUBLISH: RefCell<Option<(PathBuf, PathBuf)>> =
        const { RefCell::new(None) };
}

pub(super) fn publish_fixture_save(destination: &Path) {
    SAVE_BEFORE_PUBLISH.with_borrow_mut(|save| {
        if let Some((staged, destination)) = save.take_if(|(_, path)| path == destination) {
            fs::rename(staged, destination).unwrap();
        }
    });
}

#[test]
fn cursor_verification_leaves_concurrent_launcher_and_args_changes_intact() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path();
    let path = home.join("mcp.json");
    let old = json!({"command": "/fixture/old/sai", "args": ["mcp", "serve"]});
    let registration = Registration::new(old.clone(), &old, Scope::Project, false, vec![]).unwrap();
    let target = Target::generated("/fixture/new/sai".into(), None);
    let document = |entry: &Value| json!({"mcpServers": {"sai": entry}}).to_string();
    for changed in [
        old.clone(),
        json!({"command": target.argv[0], "args": ["mcp", "serve", "--bogus"]}),
        json!({"command": target.argv[0], "args": ["mcp", "serve"], "url": "https://fixture.invalid/mcp"}),
    ] {
        fs::write(&path, document(&old)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let published = Client::Cursor
            .write_json(
                &path,
                home,
                Scope::Project,
                "sai",
                &target,
                JsonUpdate::Repair(&registration),
                deadline,
            )
            .unwrap();
        // Simulate Cursor sync replacing the exact scope just published.
        let synced = document(&changed);
        let mut replacement = tempfile::NamedTempFile::new_in(home).unwrap();
        replacement.write_all(synced.as_bytes()).unwrap();
        replacement.persist(&path).unwrap();
        let error = Client::verify_cursor_repair(
            &path,
            Scope::Project,
            "sai",
            &target,
            published,
            deadline,
        )
        .unwrap_err();
        assert!(error.contains("Cursor did not load the repaired Sai registration"));
        assert_eq!(fs::read_to_string(&path).unwrap(), synced);
    }
}

#[test]
fn cursor_verification_timeout_restores_its_own_replacement() {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("mcp.json");
    let original =
        r#"{"mcpServers":{"sai":{"command":"/fixture/old/sai","args":["mcp","serve"]}}}"#;
    fs::write(&path, original).unwrap();
    let replacement = original.replace("old", "new");
    let deadline = Instant::now() + Duration::from_secs(3);
    let published = edit(&path, false, deadline, |_| Ok(replacement.clone())).unwrap();
    let target = Target::generated("/fixture/new/sai".into(), None);
    let expired = Instant::now() - Duration::from_millis(1);
    assert!(
        Client::verify_cursor_repair(&path, Scope::User, "sai", &target, published, expired)
            .is_err()
    );
    assert_eq!(fs::read_to_string(path).unwrap(), original);
}

#[test]
fn codex_edits_preserve_other_servers_and_refuse_stale_removals() {
    let target = Target::generated("/fixture/sai".into(), Some("/fixture/home".into()));
    let entry = json!({"command":"/fixture/sai","args":["mcp","serve"]});
    let old = Registration::new(entry.clone(), &entry, Scope::User, false, vec![]).unwrap();
    for source in [
        "# keep\nroot.flag = true\n[mcp_servers.other]\ncommand = 'other'\n",
        "# keep\nroot.flag = true\nmcp_servers.other.command = 'other'\n",
        "# keep\nroot.flag = true\nmcp_servers = { other = { command = 'other' } }\n",
        "# keep\nroot.flag = true\n[mcp_servers.other]\ncommand = 'other'\n[mcp_servers.sai]\ncommand='obsolete'\nenabled=false\nenv={OLD='old'}\n",
    ] {
        let edited = edit_codex(source.as_bytes(), "sai", &target, None).unwrap();
        assert!(edited.starts_with("# keep\nroot.flag = true"));
        let doc = edited.parse::<toml_edit::DocumentMut>().unwrap();
        let sai = &doc["mcp_servers"]["sai"];
        assert_eq!(sai["command"].as_str(), Some("/fixture/sai"));
        assert_eq!(sai["env"]["SAI_HOME"].as_str(), Some("/fixture/home"));
        assert!(sai.get("enabled").is_none() && sai["env"].get("OLD").is_none());
        let changed = edited.replace("/fixture/sai", "/replacement/sai");
        assert!(remove_codex(changed.as_bytes(), "sai", &old).is_err());
        assert!(edit_codex(changed.as_bytes(), "sai", &target, Some(&old)).is_err());
        let removed = remove_codex(edited.as_bytes(), "sai", &old).unwrap();
        let doc = removed.parse::<toml_edit::DocumentMut>().unwrap();
        assert!(doc["mcp_servers"].get("sai").is_none());
        assert_eq!(
            doc["mcp_servers"]["other"]["command"].as_str(),
            Some("other")
        );
    }
}

#[test]
fn claude_project_disablement_respects_main_checkout_and_local_settings() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path();
    let checkout = home.join("main");
    let cwd = home.join("linked");
    let disabled = |name| {
        claude_project_disabled(
            home,
            &cwd,
            &checkout,
            name,
            Instant::now() + Duration::from_secs(2),
        )
        .unwrap()
    };
    for dir in [&checkout, &cwd] {
        let config = dir.join(".claude/settings.local.json");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        assert!(!disabled("sai"));
        fs::write(&config, r#"{"disabledMcpjsonServers":["sai"]}"#).unwrap();
        assert!(disabled("sai"));
        assert!(!disabled("other"));
        fs::remove_file(config).unwrap();
    }
}
