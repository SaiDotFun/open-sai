use std::{collections::BTreeMap, time::Duration};

use reqwest::{Client, RequestBuilder, Url};
use sai_core::errors::SaiError;
use serde::Deserialize;
use serde_json::json;

use super::{SKILL_PATH, SKILL_REPOSITORY, skill_error};

pub(super) const RAW: &str = "https://raw.githubusercontent.com/";
pub(super) const API: &str = "https://api.github.com/";
const REPO: &str = "Unique-Divine/jiyuu";
const MAX_TREE_BYTES: usize = 4 * 1024 * 1024;
const MAX_SKILL_BYTES: usize = 1024 * 1024;
const MAX_FILES: usize = 64;

fn client() -> Result<Client, SaiError> {
    Client::builder()
        .user_agent(concat!("sai-cli/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| skill_error("Could not start the GitHub HTTP client."))
}

fn url(base: &str, prefix: &str, reference: &str, path: &str) -> Result<Url, SaiError> {
    if reference.is_empty() || matches!(reference, "." | "..") {
        return Err(SaiError::usage("Pass a branch, tag, or commit to --ref."));
    }
    let mut url = Url::parse(base).expect("GitHub base URL");
    url.path_segments_mut()
        .expect("GitHub URL supports path segments")
        .pop_if_empty()
        .extend(prefix.split('/'))
        .push(reference)
        .extend(path.split('/').filter(|part| !part.is_empty()));
    Ok(url)
}

fn valid_path(path: &str) -> bool {
    path.split('/').all(|part| {
        !matches!(part, "" | "." | "..")
            && !part.contains(['\\', ':'])
            && !part.ends_with(['.', ' '])
            && !part.chars().any(char::is_control)
    })
}

async fn get(request: RequestBuilder, limit: usize) -> Result<Vec<u8>, SaiError> {
    let transport = || skill_error("Could not reach GitHub or read its response.");
    let mut response = request.send().await.map_err(|_| transport())?;
    if !response.status().is_success() {
        return Err(skill_error(format!(
            "GitHub returned HTTP {}.",
            response.status().as_u16()
        )));
    }
    let too_large = || skill_error("The GitHub response exceeded the skill download limit.");
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| transport())? {
        if chunk.len() > limit - bytes.len() {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn raw_page(base: &str, reference: &str, name: &str) -> Result<Url, SaiError> {
    url(base, REPO, reference, &format!("{SKILL_PATH}/{name}"))
}

pub(super) async fn show(
    base: &str,
    reference: &str,
    page: Option<&str>,
) -> Result<Vec<u8>, SaiError> {
    let page = page.unwrap_or("SKILL");
    if !valid_path(page) {
        return Err(SaiError::usage(
            "Pass a skill-relative Markdown path to --page.",
        ));
    }
    let filename;
    let name = if page.ends_with(".md") {
        page
    } else {
        filename = format!("{page}.md");
        &filename
    };
    let target = raw_page(base, reference, name)?;
    let fetch = async { get(client()?.get(target), MAX_SKILL_BYTES).await };
    fetch.await.map_err(|error| {
        skill_error(format!(
            "Could not fetch the skill page. {} Omit --ref to read the packaged skill.",
            error.message
        ))
    })
}

#[derive(Deserialize)]
struct Commit {
    sha: String,
}

#[derive(Deserialize)]
struct Tree {
    truncated: bool,
    tree: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    path: String,
    mode: String,
    size: Option<usize>,
}

pub(super) async fn download(
    api: &str,
    raw: &str,
    reference: &str,
) -> Result<BTreeMap<String, Vec<u8>>, SaiError> {
    let client = client()?;
    let lookup = url(api, "repos/Unique-Divine/jiyuu/commits", reference, "")?;
    let accept = "application/vnd.github+json";
    let metadata = |target| client.get(target).header("Accept", accept);
    let commit: Commit = serde_json::from_slice(&get(metadata(lookup), MAX_TREE_BYTES).await?)
        .map_err(|_| skill_error("GitHub returned an invalid commit response."))?;
    let sha = &commit.sha;
    if sha.len() != 40 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(skill_error("GitHub returned an invalid commit SHA."));
    }
    // Read every file from the same commit even if a branch moves during the install.
    let mut target = url(api, "repos/Unique-Divine/jiyuu/git/trees", sha, "")?;
    target.set_query(Some("recursive=1"));
    let tree: Tree = serde_json::from_slice(&get(metadata(target), MAX_TREE_BYTES).await?)
        .map_err(|_| skill_error("GitHub returned an invalid tree response."))?;
    if tree.truncated {
        return Err(skill_error(
            "GitHub returned an incomplete tree. No skill was installed.",
        ));
    }

    let mut expected = BTreeMap::new();
    let mut remaining = MAX_SKILL_BYTES;
    let prefix = format!("{SKILL_PATH}/");
    for entry in &tree.tree {
        let Some(name) = entry.path.strip_prefix(&prefix) else {
            continue;
        };
        if entry.mode == "040000" {
            continue;
        }
        let Some(size) = entry
            .size
            .filter(|_| matches!(entry.mode.as_str(), "100644" | "100755"))
        else {
            return Err(skill_error(
                "The skill tree contains an entry that is not a regular file.",
            ));
        };
        if !valid_path(name) || name.eq_ignore_ascii_case(".source.json") {
            return Err(skill_error("The skill tree contains an invalid file path."));
        }
        if expected.insert(name, size).is_some() {
            return Err(skill_error(
                "The skill tree contains a duplicate file path.",
            ));
        }
        remaining = remaining
            .checked_sub(size)
            .filter(|_| expected.len() <= MAX_FILES)
            .ok_or_else(|| {
                skill_error("The skill exceeds the download limit of 64 files or 1 MiB.")
            })?;
    }
    if !expected.contains_key("SKILL.md") {
        return Err(skill_error("The requested ref has no sai SKILL.md."));
    }

    let mut files = BTreeMap::new();
    for (name, size) in expected {
        let data = get(client.get(raw_page(raw, sha, name)?), size).await?;
        if data.len() != size {
            return Err(skill_error(
                "The downloaded skill file size differs from the GitHub tree.",
            ));
        }
        files.insert(name.to_owned(), data);
    }
    if !std::str::from_utf8(&files["SKILL.md"])
        .is_ok_and(|page| page.replace("\r\n", "\n").starts_with("---\nname: sai\n"))
    {
        return Err(skill_error(
            "The downloaded SKILL.md has no sai skill frontmatter.",
        ));
    }
    let record = json!({
        "repository": SKILL_REPOSITORY, "path": SKILL_PATH, "ref": sha, "commit": sha
    });
    files.insert(
        ".source.json".into(),
        serde_json::to_vec_pretty(&record).expect("source record is serializable"),
    );
    Ok(files)
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    use super::*;
    use crate::skill::install_dir;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn serve(responses: Vec<(String, u16, String)>) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let thread = thread::spawn(move || {
            for (path, status, body) in responses {
                let mut socket = crate::loopback::accept(&listener).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                if status == 0 {
                    continue;
                }
                let mut request = BufReader::new(&mut socket);
                let mut line = String::new();
                request.read_line(&mut line).unwrap();
                assert_eq!(line, format!("GET {path} HTTP/1.1\r\n"));
                loop {
                    line.clear();
                    assert_ne!(request.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                write!(
                    socket,
                    "HTTP/1.1 {status} test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        (format!("http://{address}/"), thread)
    }

    fn install_responses(entries: serde_json::Value) -> Vec<(String, u16, String)> {
        vec![
            (
                format!("/repos/{REPO}/commits/main"),
                200,
                json!({"sha": SHA}).to_string(),
            ),
            (
                format!("/repos/{REPO}/git/trees/{SHA}?recursive=1"),
                200,
                json!({"truncated": false, "tree": entries}).to_string(),
            ),
        ]
    }

    #[tokio::test]
    async fn skill_remote_show_reads_a_page_at_the_requested_ref() {
        let (base, server) = serve(vec![(
            format!("/{REPO}/release%2Fv1/{SKILL_PATH}/workflows/reconciliation.md"),
            200,
            "# Reconciliation\n".into(),
        )]);
        let body = show(&base, "release/v1", Some("workflows/reconciliation.md"))
            .await
            .unwrap();
        assert_eq!(body, b"# Reconciliation\n");
        server.join().unwrap();
    }

    #[tokio::test]
    async fn skill_remote_show_suggests_the_packaged_copy_on_network_failure() {
        let (base, server) = serve(vec![(String::new(), 0, String::new())]);
        let error = show(&base, "main", None).await.unwrap_err();
        assert!(error.message.contains("Could not reach GitHub"));
        assert!(
            error
                .message
                .contains("Omit --ref to read the packaged skill")
        );
        server.join().unwrap();
    }

    #[tokio::test]
    async fn skill_remote_install_uses_files_from_one_commit() {
        let skill = "---\nname: sai\n---\n";
        let page = "# New page\n";
        let mut responses = install_responses(json!([
            {"path": "elsewhere", "mode": "120000", "size": 4000000},
            {"path": "ai-skills/sai/SKILL.md", "mode": "100644", "size": skill.len()},
            {"path": "ai-skills/sai/workflows", "mode": "040000"},
            {"path": "ai-skills/sai/workflows/new.md", "mode": "100644", "size": page.len()}
        ]));
        responses.extend([
            (
                format!("/{REPO}/{SHA}/{SKILL_PATH}/SKILL.md"),
                200,
                skill.into(),
            ),
            (
                format!("/{REPO}/{SHA}/{SKILL_PATH}/workflows/new.md"),
                200,
                page.into(),
            ),
        ]);
        let mut pinned_responses = responses.clone();
        pinned_responses[0].0 = format!("/repos/{REPO}/commits/{SHA}");
        responses.extend(pinned_responses);
        let (base, server) = serve(responses);
        let files = download(&base, &base, "main").await.unwrap();
        let files: Vec<_> = files
            .iter()
            .map(|(name, data)| (name.as_str(), data.as_slice()))
            .collect();
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("sai");
        assert_eq!(install_dir(&dir, false, &files).unwrap(), "installed");
        assert_eq!(
            std::fs::read_to_string(dir.join("workflows/new.md")).unwrap(),
            page
        );
        assert_eq!(super::super::source_record(&files)["commit"], SHA);
        let pinned = download(&base, &base, SHA).await.unwrap();
        let pinned: Vec<_> = pinned
            .iter()
            .map(|(name, data)| (name.as_str(), data.as_slice()))
            .collect();
        assert_eq!(install_dir(&dir, false, &pinned).unwrap(), "unchanged");
        std::fs::write(dir.join("workflows/new.md"), "Local edit").unwrap();
        let error = install_dir(&dir, false, &files).unwrap_err();
        assert!(error.message.contains("--force"));
        assert_eq!(
            std::fs::read_to_string(dir.join("workflows/new.md")).unwrap(),
            "Local edit"
        );
        server.join().unwrap();
    }

    #[tokio::test]
    async fn skill_remote_install_checks_the_tree_before_fetching_files() {
        for (path, mode, size, message) in [
            ("SKILL.md", "100644", MAX_SKILL_BYTES + 1, "download limit"),
            ("SKILL.md", "120000", 100, "regular file"),
            ("../outside.md", "100644", 100, "invalid file path"),
        ] {
            let (base, server) = serve(install_responses(json!([
                {"path": format!("{SKILL_PATH}/{path}"), "mode": mode, "size": size}
            ])));
            let error = download(&base, &base, "main").await.unwrap_err();
            assert!(error.message.contains(message), "{}", error.message);
            server.join().unwrap();
        }
    }
}
