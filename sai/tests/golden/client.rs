use std::{
    env,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    process,
};

use serde_json::{Value, json};
use toml_edit::{DocumentMut, Item};

pub(crate) fn run(program: &str, args: &[String]) {
    let home = env::var_os("HOME").unwrap();
    let home = Path::new(&home);
    let cwd = env::current_dir().unwrap();
    let project = cwd == home;
    let scope = if project { "project" } else { "user" };
    let mut trace = OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("argv.jsonl"))
        .unwrap();
    let command: Vec<_> = [program, scope]
        .into_iter()
        .chain(args.iter().map(String::as_str))
        .collect();
    writeln!(trace, "{}", json!(command)).unwrap();
    match program {
        "codex" => codex(home, project, args),
        "claude" => claude(home, &cwd, args),
        _ => panic!("unexpected launcher invocation"),
    }
}

fn codex(home: &Path, project: bool, args: &[String]) {
    let name = &args[2];
    assert_eq!(args[..4], ["mcp", "get", name, "--json"]);
    let config = home.join(".codex/config.toml");
    let project_config = home.join(".codex/project.json");
    let mut entry = fs::read_to_string(config)
        .ok()
        .map(|text| toml_json(text.parse::<DocumentMut>().unwrap().as_item()))
        .map(|settings| settings["mcp_servers"][name].clone())
        .unwrap_or_default();
    if project && name == "sai" && project_config.exists() {
        if entry.is_null() && home.join("fail-second-project-query").exists() {
            let marker = home.join("first-project-query");
            if marker.exists() {
                process::exit(9);
            }
            fs::write(marker, "").unwrap();
        }
        entry = read_json(&project_config);
    }
    if entry.is_null() {
        if project && name == "sai-mcp" && home.join("drop-codex-after-discovery").exists() {
            fs::remove_file(home.join("bin/codex")).unwrap();
        }
        if name == "sai" && home.join("fail-uninstall-verification").exists() {
            process::exit(9);
        }
        eprintln!("Error: No MCP server named '{name}' found.");
        process::exit(1);
    }
    for pair in args[4..].chunks_exact(2) {
        assert_eq!(pair[0], "-c");
        let (key, value) = pair[1].split_once('=').unwrap();
        let key = key.strip_prefix(&format!("mcp_servers.{name}.")).unwrap();
        let parsed: DocumentMut = format!("item = {value}").parse().unwrap();
        entry[key] = toml_json(&parsed["item"]);
    }
    if home.join("fail-verification").exists()
        && entry["command"] == home.join("bin/sai").to_str().unwrap()
    {
        eprintln!("private-fixture-value-must-stay-in-client-config");
        process::exit(9);
    }
    let mut reply = json!({"enabled": entry["enabled"].as_bool().unwrap_or(true)});
    for key in ["enabled_tools", "disabled_tools"] {
        if let Some(value) = entry.get(key) {
            reply[key] = value.clone();
        }
    }
    entry["type"] = json!("stdio");
    reply["transport"] = entry;
    println!("{reply}");
}

fn claude(home: &Path, cwd: &Path, args: &[String]) {
    assert_eq!(args[0], "mcp");
    assert_eq!(args[2], "--scope");
    let (scope, name) = (args[3].as_str(), args[4].as_str());
    let path = if scope == "project" {
        cwd.join(".mcp.json")
    } else {
        home.join(".claude.json")
    };
    let mut data = read_json(&path);
    let holder = if scope == "local" {
        &mut data["projects"][cwd.to_str().unwrap()]
    } else {
        &mut data
    };
    if args[1] == "remove" {
        assert!(
            holder["mcpServers"]
                .as_object_mut()
                .unwrap()
                .remove(name)
                .is_some()
        );
    } else {
        let divider = args.iter().position(|arg| arg == "--").unwrap();
        let env: serde_json::Map<String, Value> = args[5..divider]
            .iter()
            .map(|arg| {
                let (name, value) = arg.strip_prefix("--env=").unwrap().split_once('=').unwrap();
                (name.to_owned(), json!(value))
            })
            .collect();
        holder["mcpServers"][name] = json!({
            "type": "stdio",
            "command": args[divider + 1],
            "args": args[divider + 2..],
            "env": env,
        });
    }
    fs::write(path, data.to_string()).unwrap();
}

fn read_json(path: &Path) -> Value {
    fs::read(path).map_or(json!({}), |bytes| serde_json::from_slice(&bytes).unwrap())
}

fn toml_json(item: &Item) -> Value {
    if let Some(table) = item.as_table_like() {
        return Value::Object(
            table
                .iter()
                .map(|(key, value)| (key.to_owned(), toml_json(value)))
                .collect(),
        );
    }
    if let Some(array) = item.as_array() {
        return Value::Array(
            array
                .iter()
                .cloned()
                .map(Item::Value)
                .map(|value| toml_json(&value))
                .collect(),
        );
    }
    if let Some(text) = item.as_str() {
        return json!(text);
    }
    if let Some(value) = item.as_bool() {
        return json!(value);
    }
    Value::Null
}
