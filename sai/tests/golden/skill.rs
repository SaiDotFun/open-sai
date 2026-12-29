use std::{fs, path::Path};

use serde_json::Value;
use sha2::{Digest, Sha256};

const FILES: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/skill.rs"));

// Compare the printed bytes before applying any timestamp or version substitutions.
pub(super) fn stdout(case: &str, text: &str, home: &Path) -> String {
    match case {
        "skill-flag" | "skill-show" => {
            assert_eq!(text, include_str!("../../../skills/sai/SKILL.md"));
            return "<SKILL.md>".into();
        }
        "skill-page" => {
            assert_eq!(text, include_str!("../../../skills/sai/trading-safety.md"));
            return "<trading-safety.md>".into();
        }
        _ => {}
    }

    let source: Value =
        serde_json::from_str(include_str!("../../../skills/sai/.source.json")).unwrap();
    let commit = source["commit"].as_str().unwrap();
    let mut digest = Sha256::new();
    for &(name, data) in FILES {
        for bytes in [name.as_bytes(), data] {
            digest.update((bytes.len() as u64).to_be_bytes());
            digest.update(bytes);
        }
    }
    let hash = format!("{:x}", digest.finalize());
    let directory = if case == "skill-install" {
        home.join("sai/agent-skill")
    } else {
        home.join(".cache/sai/skills").join(&hash)
    };
    for &(name, data) in FILES {
        assert_eq!(fs::read(directory.join(name)).unwrap(), data, "{name}");
    }

    let mut pages = Vec::new();
    let mut links = Vec::new();
    for &(name, _) in FILES {
        if let Some(page) = name.strip_suffix(".md") {
            if page != "SKILL" {
                pages.push(format!(r#""{page}""#));
            }
            links.push(format!(r#""{name}": "https://github.com/Unique-Divine/jiyuu/blob/<REF>/ai-skills/sai/{name}""#));
        }
    }
    let links = links.join(", ");
    text.replace(&links.replace("<REF>", commit), "<PINNED-PAGES>")
        .replace(&links.replace("<REF>", "main"), "<LATEST-PAGES>")
        .replace(&pages.join(", "), "<PAGES>")
        .replace(&hash, "<SKILL-HASH>")
        .replace(
            &format!(r#""files": {}"#, FILES.len()),
            r#""files": <FILES>"#,
        )
        .replace(
            &format!(r#""ref": {}"#, source["ref"]),
            r#""ref": "<SKILL-REF>""#,
        )
        .replace(commit, "<SKILL-COMMIT>")
}
