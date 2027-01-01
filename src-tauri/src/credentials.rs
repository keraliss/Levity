//! The provider secret never goes into serialized settings or an OS command argument.
use crate::settings::{Provider, Settings};
use sha2::{Digest, Sha256};
use std::path::Path;

#[cfg(not(test))]
const SERVICE: &str = "dev.levity.desktop.provider";

#[cfg(all(not(test), target_os = "macos"))]
mod store {
    use super::SERVICE;
    use security_framework::passwords::{
        delete_generic_password, get_generic_password, set_generic_password,
    };
    pub fn put(account: &str, key: &str) -> Result<(), String> {
        set_generic_password(SERVICE, account, key.as_bytes())
            .map_err(|e| format!("Could not save provider key in Keychain: {e}"))
    }
    pub fn get(account: &str) -> Result<String, String> {
        let bytes = get_generic_password(SERVICE, account)
            .map_err(|e| format!("Could not read provider key from Keychain: {e}"))?;
        String::from_utf8(bytes).map_err(|_| "Invalid provider key".into())
    }
    pub fn delete(account: &str) -> Result<(), String> {
        delete_generic_password(SERVICE, account)
            .map_err(|e| format!("Could not remove provider key from Keychain: {e}"))
    }
}

#[cfg(all(not(test), not(target_os = "macos")))]
mod store {
    use super::SERVICE;
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    fn run(action: &str, account: &str, key: Option<&str>) -> Result<String, String> {
        let mut cmd = Command::new("/usr/bin/secret-tool");
        cmd.arg(action);
        if key.is_some() {
            cmd.arg("--label=Levity provider key");
        }
        let mut child = cmd
            .args(["service", SERVICE, "account", account])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(
                |_| "Install libsecret-tools and unlock your login keyring to use provider keys",
            )?;
        if let Some(key) = key {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(key.as_bytes())
                .map_err(|_| "Could not send key to Secret Service")?;
        }
        let out = child
            .wait_with_output()
            .map_err(|_| "Secret Service unavailable")?;
        if !out.status.success() {
            return Err("Could not access provider key. Check your login keyring.".into());
        }
        Ok(String::from_utf8(out.stdout)
            .map_err(|_| "Invalid key")?
            .trim_end()
            .to_owned())
    }
    pub fn put(account: &str, key: &str) -> Result<(), String> {
        run("store", account, Some(key)).map(|_| ())
    }
    pub fn get(account: &str) -> Result<String, String> {
        run("lookup", account, None)
    }
    pub fn delete(account: &str) -> Result<(), String> {
        run("clear", account, None).map(|_| ())
    }
}

// Prevent an edited URL or a copied reference from reusing another endpoint's key.
fn account(p: &Provider, id: &str) -> String {
    let mut hash = Sha256::new();
    for field in [p.id.as_str(), p.base(), id] {
        hash.update(field.as_bytes());
        hash.update([0]);
    }
    format!("{:x}", hash.finalize())
}
pub async fn lookup(p: &Provider) -> Result<Option<String>, String> {
    if let Some(key) = p.api_key() {
        return Ok(Some(key.to_string()));
    }
    let Some(id) = &p.key_ref else {
        return Ok(None);
    };
    let name = account(p, id);
    let value = tokio::task::spawn_blocking(move || store::get(&name))
        .await
        .map_err(|_| "Key store unavailable")??;
    if value.is_empty() {
        return Err("Saved provider key is empty".into());
    }
    Ok(Some(value))
}

fn replace(p: &mut Provider, created: &mut Vec<String>) -> Result<(), String> {
    p.key_ref = None;
    if let Some(key) = p.api_key() {
        let id = uuid::Uuid::new_v4().to_string();
        let name = account(p, &id);
        store::put(&name, key)?;
        created.push(name.clone());
        if store::get(&name)? != key {
            return Err("Could not verify stored provider key".into());
        }
        p.key_ref = Some(id);
    }
    p.api_key = None;
    Ok(())
}

fn rollback(created: Vec<String>) {
    for name in created {
        let _ = store::delete(&name);
    }
}

// Update only the key fields so migrations preserve unrelated and unknown settings.
pub fn migrate(path: &Path, bytes: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Ok(None);
    };
    let mut created = vec![];
    let result = (|| {
        let Some(providers) = value.get_mut("providers").and_then(|v| v.as_array_mut()) else {
            return Ok(None);
        };
        let mut changed = false;
        for item in providers {
            if item.get("apiKey").is_none() {
                continue;
            }
            let mut p: Provider =
                serde_json::from_value(item.clone()).map_err(|_| "Invalid provider settings")?;
            if p.api_key().is_some() {
                replace(&mut p, &mut created)?;
                item["keyRef"] = serde_json::json!(p.key_ref);
            }
            item.as_object_mut().unwrap().remove("apiKey");
            changed = true;
        }
        if !changed {
            return Ok(None);
        }
        let bytes = serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?;
        crate::chat::write_private(path, &bytes)?;
        Ok(Some(bytes))
    })();
    if result.is_err() {
        rollback(created)
    }
    result
}

fn codex_provider(settings: &Settings) -> Provider {
    Provider {
        id: "codex-api".into(),
        base_url: "https://api.openai.com/v1".into(),
        key_ref: settings.codex_key_ref.clone(),
        ..Default::default()
    }
}

pub async fn codex_key(settings: &Settings) -> Result<String, String> {
    lookup(&codex_provider(settings))
        .await?
        .ok_or_else(|| "Set the Codex API key in Models & agents.".into())
}

pub fn save(path: &Path, old: &Settings, next: &mut Settings) -> Result<(), String> {
    let mut created = vec![];
    let result = (|| {
        next.codex_key_ref = old.codex_key_ref.clone();
        if let Some(key) = next.codex_api_key.take() {
            let mut provider = codex_provider(old);
            provider.api_key = Some(key);
            replace(&mut provider, &mut created)?;
            next.codex_key_ref = provider.key_ref;
        }
        for p in &mut next.providers {
            let prev = old.provider(&p.id);
            if p.api_key.is_none() {
                if let Some(prev) = prev {
                    if (prev.api_key().is_some() || prev.key_ref.is_some())
                        && p.base() != prev.base()
                    {
                        return Err("Enter a new key or clear the saved key before changing the provider URL.".into());
                    }
                    p.key_ref = prev.key_ref.clone();
                    p.api_key = prev.api_key.clone();
                } else {
                    p.key_ref = None
                }
            }
            if p.api_key.is_some() {
                replace(p, &mut created)?;
            }
        }
        next.save(path)
    })();
    if let Err(e) = result {
        rollback(created);
        return Err(e);
    }
    if let Some(id) = &old.codex_key_ref
        && old.codex_key_ref != next.codex_key_ref
        && let Err(e) = store::delete(&account(&codex_provider(old), id))
    {
        eprintln!("levity: {e}");
    }
    for p in &old.providers {
        if let Some(id) = &p.key_ref
            && !next
                .providers
                .iter()
                .any(|n| n.key_ref.as_ref() == Some(id))
        {
            if let Err(e) = store::delete(&account(p, id)) {
                eprintln!("levity: {e}")
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod store {
    use std::{
        collections::HashMap,
        sync::{LazyLock, Mutex},
    };
    static ITEMS: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);
    pub fn get(id: &str) -> Result<String, String> {
        ITEMS
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or("Missing key".into())
    }
    pub fn put(id: &str, key: &str) -> Result<(), String> {
        if key == "locked-demo" {
            return Err("Locked".into());
        }
        ITEMS.lock().unwrap().insert(id.into(), key.into());
        Ok(())
    }
    pub fn delete(id: &str) -> Result<(), String> {
        ITEMS.lock().unwrap().remove(id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn codex_key_is_private_and_removable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let old = Settings::default();
        let mut next = old.clone();
        next.codex_api_key = Some("test-secret".into());
        save(&path, &old, &mut next).unwrap();
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("test-secret")
        );
        assert_eq!(
            codex_key(&Settings::load(&path)).await.unwrap(),
            "test-secret"
        );
        let mut cleared = next.clone();
        cleared.codex_api_key = Some(String::new());
        save(&path, &next, &mut cleared).unwrap();
        assert!(codex_key(&next).await.is_err());
        assert!(codex_key(&cleared).await.is_err());
    }

    #[tokio::test]
    async fn failed_migration_and_save_preserve_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let original = r#"{"providers":[{"id":"abc","baseUrl":"https://example.org","apiKey":"locked-demo"}]}"#;
        std::fs::write(&path, original).unwrap();
        let old = Settings::load(&path);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert!(!serde_json::to_string(&old).unwrap().contains("locked-demo"));
        let mut next = old.clone();
        next.providers.last_mut().unwrap().api_key = Some("replacement".into());
        assert!(save(&path.join("invalid"), &old, &mut next).is_err());
        let staged = next.provider("abc").unwrap();
        assert!(staged.key_ref.is_some());
        assert!(lookup(staged).await.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        std::fs::write(&path, r#"{"apiKey":"incomplete"#).unwrap();
        let damaged = Settings::load(&path);
        assert!(damaged.save(&path).is_err());
    }

    #[tokio::test]
    async fn migrate_redact_retain_rotate_and_clear() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path,r#"{"extra":1,"providers":[{"id":"abc","baseUrl":"https://example.org","apiKey":"test-secret"}]}"#).unwrap();
        let old = Settings::load(&path);
        let p = old.provider("abc").unwrap();
        assert_eq!(lookup(p).await.unwrap().as_deref(), Some("test-secret"));
        let disk = std::fs::read_to_string(&path).unwrap();
        assert!(!disk.contains("test-secret") && disk.contains("extra"));
        assert!(!serde_json::to_string(&old).unwrap().contains("test-secret"));
        let mut next = old.clone();
        save(&path, &old, &mut next).unwrap();
        let provider = next.providers.last_mut().unwrap();
        provider.base_url = "https://other.example".into();
        assert!(lookup(provider).await.is_err());
        assert!(save(&path, &old, &mut next).is_err());
        next.providers.last_mut().unwrap().api_key = Some("replacement".into());
        save(&path, &old, &mut next).unwrap();
        assert!(lookup(p).await.is_err());
        assert_eq!(
            lookup(next.provider("abc").unwrap())
                .await
                .unwrap()
                .unwrap(),
            "replacement"
        );
        let mut cleared = next.clone();
        cleared.providers.last_mut().unwrap().api_key = Some(String::new());
        save(&path, &next, &mut cleared).unwrap();
        assert!(lookup(next.provider("abc").unwrap()).await.is_err());
        assert!(
            lookup(cleared.provider("abc").unwrap())
                .await
                .unwrap()
                .is_none()
        );
    }
}
