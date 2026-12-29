use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Component, Path},
};

use aes_gcm::{Aes256Gcm, KeyInit, aead::Aead};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::normalize::Names;

#[derive(Deserialize)]
pub(crate) struct SeedFile {
    path: String,
    mode: u32,
    text: Option<String>,
    bytes: Option<String>,
    sql: Option<String>,
    link: Option<String>,
    client: Option<bool>,
}

impl SeedFile {
    pub(crate) fn write(&self, home: &Path, names: &Names) {
        let path = names.expand(&self.path);
        let relative = Path::new(&path);
        assert!(
            relative
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
            "expected a path relative to the fixture home"
        );
        let path = home.join(relative);
        if self.client == Some(true) {
            symlink(std::env::current_exe().unwrap(), path).unwrap();
            return;
        }
        if let Some(link) = &self.link {
            symlink(names.expand(link), path).unwrap();
            return;
        }
        if let Some(content) = &self.text {
            fs::write(&path, names.expand(content)).unwrap();
        } else if let Some(content) = &self.bytes {
            fs::write(&path, STANDARD.decode(content).unwrap()).unwrap();
        } else if let Some(sql) = &self.sql {
            rusqlite::Connection::open(&path)
                .unwrap()
                .execute_batch(&names.expand(sql))
                .unwrap();
        } else {
            fs::create_dir_all(&path).unwrap();
        }
        fs::set_permissions(path, fs::Permissions::from_mode(self.mode)).unwrap();
    }
}

#[derive(Deserialize)]
pub(crate) struct Sessions {
    sessions: Vec<Value>,
    malformed_expiry: Option<String>,
}

impl Sessions {
    pub(crate) fn write(&self, home: &Path, names: &Names) {
        let file = home.join("sai/trader/sessions.json");
        if self.sessions.is_empty() {
            return;
        }
        let mut sessions = Map::new();
        let mut active = String::new();
        for value in &self.sessions {
            let mut session: Value =
                serde_json::from_str(&names.expand(&value.to_string())).unwrap();
            active = session["evmAddress"].as_str().unwrap().to_ascii_lowercase();
            if active == "0x1111111111111111111111111111111111111111" {
                match self.malformed_expiry.as_deref() {
                    Some("missing") => {
                        session.as_object_mut().unwrap().remove("expiresAt");
                    }
                    Some("numeric") => session["expiresAt"] = json!(123),
                    _ => (),
                }
            }
            sessions.insert(active.clone(), session);
        }
        // These are synthetic sessions in a temporary profile. Write the v3
        // envelope directly so malformed expiry fixtures reach the real reader.
        let key = Sha256::digest(b"sai-cli keyring-backend test; not a secret");
        let random = uuid::Uuid::new_v4();
        let nonce = aes_gcm::Nonce::from_slice(&random.as_bytes()[..12]);
        let encrypted = Aes256Gcm::new_from_slice(&key)
            .unwrap()
            .encrypt(
                nonce,
                aes_gcm::aead::Payload {
                    msg: &serde_json::to_vec(&json!({"active": active, "sessions": sessions}))
                        .unwrap(),
                    aad: b"sai-sessions-v3",
                },
            )
            .unwrap();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(
            &file,
            json!({"version":3,"nonce":STANDARD.encode(nonce),"ciphertext":STANDARD.encode(encrypted)}).to_string(),
        ).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
    }
}
