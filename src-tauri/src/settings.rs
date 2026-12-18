//! Persisted app settings (see docs/LOCAL_AGENT.md).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Id of the built-in managed provider (Levity-run `llama-server`).
pub const LOCAL_PROVIDER: &str = "local";
pub const KV_CACHE_TYPES: [&str; 3] = ["f16", "q8_0", "q4_0"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    #[default]
    Ollama,
    Openai,
    Managed,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
}

impl Provider {
    pub fn api_key(&self) -> Option<&str> {
        self.api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
    }
    pub fn base(&self) -> &str {
        self.base_url.trim().trim_end_matches('/')
    }
    /// Whether to send llama.cpp-style `chat_template_kwargs` (OpenAI's own API rejects them).
    pub fn accepts_template_kwargs(&self) -> bool {
        match self.kind {
            ProviderKind::Managed => true,
            ProviderKind::Openai => !self.base().contains("api.openai.com"),
            ProviderKind::Ollama => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Approval {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "ask-writes")]
    AskWrites,
    #[serde(rename = "ask-all")]
    AskAll,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub providers: Vec<Provider>,
    pub default_provider: String,
    pub default_model: String,
    pub approval: Approval,
    pub context_length: u32,
    pub system_prompt: String,
    pub claude_permission_mode: String,
    /// Default model for new Claude Code tabs; `""` = the CLI's default.
    pub claude_default_model: String,
    pub codex_approval: String,
    pub codex_sandbox: String,
    /// Default model for new Codex tabs; `""` = the CLI's default.
    pub codex_default_model: String,
    /// `""` = auto-discover `agy`.
    pub agy_path: String,
    /// Pass `--dangerously-skip-permissions` to `agy -p` so tools can run headlessly.
    pub agy_auto_approve: bool,
    /// Default model for new Antigravity tabs; `""` = the CLI's default.
    pub agy_default_model: String,
    /// Folders searched recursively for GGUF files (`~` allowed).
    pub model_dirs: Vec<String>,
    /// `""` = auto-discover `llama-server`.
    pub llama_server_path: String,
    /// Unload the managed model after this many idle minutes; 0 = never.
    pub idle_minutes: u32,
    /// KV cache type for the managed runtime: `f16` | `q8_0` | `q4_0`.
    pub kv_cache_type: String,
}

/// Expands a leading `~` to `$HOME`.
pub fn expand_tilde(path: &str) -> PathBuf {
    let path = path.trim();
    if (path == "~" || path.starts_with("~/"))
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(path.strip_prefix("~/").unwrap_or(""));
    }
    PathBuf::from(path)
}

pub fn local_provider() -> Provider {
    Provider {
        id: LOCAL_PROVIDER.into(),
        name: "Local models".into(),
        kind: ProviderKind::Managed,
        base_url: String::new(),
        api_key: None,
    }
}

pub fn default_providers() -> Vec<Provider> {
    let p = |id: &str, name: &str, kind, url: &str| Provider {
        id: id.into(),
        name: name.into(),
        kind,
        base_url: url.into(),
        api_key: None,
    };
    vec![
        local_provider(),
        p(
            "ollama",
            "Ollama",
            ProviderKind::Ollama,
            "http://localhost:11434",
        ),
        p(
            "lmstudio",
            "LM Studio",
            ProviderKind::Openai,
            "http://localhost:1234/v1",
        ),
        p(
            "llamacpp",
            "llama.cpp",
            ProviderKind::Openai,
            "http://localhost:8080/v1",
        ),
    ]
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            providers: default_providers(),
            default_provider: LOCAL_PROVIDER.into(),
            default_model: String::new(),
            approval: Approval::Auto,
            context_length: 32768,
            system_prompt: String::new(),
            claude_permission_mode: "auto".into(),
            claude_default_model: String::new(),
            codex_approval: "never".into(),
            codex_sandbox: "workspace-write".into(),
            codex_default_model: String::new(),
            agy_path: String::new(),
            agy_auto_approve: true,
            agy_default_model: String::new(),
            model_dirs: [
                "~/models",
                "~/.cache/huggingface/hub",
                "~/.lmstudio/models",
                "~/Library/Application Support/LM Studio/models",
            ]
            .map(String::from)
            .to_vec(),
            llama_server_path: String::new(),
            idle_minutes: 10,
            kv_cache_type: "q8_0".into(),
        }
    }
}

impl Settings {
    /// Fill blanks left by partial or hand-edited files with the contract defaults.
    /// Also guarantees the built-in `local` provider exists, first in the list.
    pub fn normalized(mut self) -> Self {
        let d = Settings::default();
        if self.context_length == 0 {
            self.context_length = d.context_length;
        }
        for (field, default) in [
            (&mut self.claude_permission_mode, d.claude_permission_mode),
            (&mut self.codex_approval, d.codex_approval),
            (&mut self.codex_sandbox, d.codex_sandbox),
            (&mut self.kv_cache_type, d.kv_cache_type),
        ] {
            if field.trim().is_empty() {
                *field = default;
            }
        }
        match self.providers.iter().position(|p| p.id == LOCAL_PROVIDER) {
            Some(i) => {
                let mut local = self.providers.remove(i);
                local.kind = ProviderKind::Managed;
                if local.name.trim().is_empty() {
                    local.name = local_provider().name;
                }
                self.providers.insert(0, local);
            }
            None => self.providers.insert(0, local_provider()),
        }
        if self.provider(&self.default_provider).is_none() {
            self.default_provider = LOCAL_PROVIDER.into();
        }
        self
    }

    pub fn model_dirs_expanded(&self) -> Vec<PathBuf> {
        self.model_dirs
            .iter()
            .filter(|d| !d.trim().is_empty())
            .map(|d| expand_tilde(d))
            .collect()
    }

    pub fn provider(&self, id: &str) -> Option<&Provider> {
        self.providers.iter().find(|p| p.id == id)
    }

    pub fn load(path: &Path) -> Settings {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Settings>(&bytes).ok())
            .unwrap_or_default()
            .normalized()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        crate::chat::write_atomic(path, &json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_and_partial_files_get_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(Settings::load(&path), Settings::default());
        std::fs::write(
            &path,
            r#"{"approval":"ask-writes","unknown":1,"contextLength":8192}"#,
        )
        .unwrap();
        let s = Settings::load(&path);
        assert_eq!(s.approval, Approval::AskWrites);
        assert_eq!(s.context_length, 8192);
        assert_eq!(s.providers.len(), 4);
        assert_eq!(s.claude_permission_mode, "auto");
        assert_eq!(s.default_provider, "local");
        assert_eq!(s.idle_minutes, 10);
        assert_eq!(s.kv_cache_type, "q8_0");
        assert_eq!(s.model_dirs.len(), 4);
        s.save(&path).unwrap();
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(json["providers"][2]["baseUrl"], "http://localhost:1234/v1");
        assert_eq!(json["providers"][0]["kind"], "managed");
        assert_eq!(json["providers"][0]["id"], "local");
        assert_eq!(json["providers"][1]["kind"], "ollama");
        assert_eq!(json["llamaServerPath"], "");
        assert_eq!(json["idleMinutes"], 10);
        assert_eq!(Settings::load(&path), s);
    }

    #[test]
    fn local_provider_is_injected_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        // An older file: no `local`, Ollama default, custom provider list.
        std::fs::write(
            &path,
            r#"{"providers":[{"id":"ollama","name":"Ollama","kind":"ollama","baseUrl":"http://localhost:11434"},
                {"id":"local","name":"","kind":"openai","baseUrl":"x"}],
               "defaultProvider":"ollama","kvCacheType":""}"#,
        )
        .unwrap();
        let s = Settings::load(&path);
        assert_eq!(s.providers.len(), 2);
        assert_eq!(s.providers[0].id, "local");
        assert_eq!(s.providers[0].kind, ProviderKind::Managed);
        assert_eq!(s.providers[0].name, "Local models");
        assert_eq!(s.default_provider, "ollama");
        assert_eq!(s.kv_cache_type, "q8_0");
        std::fs::write(&path, r#"{"providers":[],"defaultProvider":"gone"}"#).unwrap();
        let s = Settings::load(&path);
        assert_eq!(s.providers, vec![local_provider()]);
        assert_eq!(s.default_provider, "local");
    }

    #[test]
    fn tilde_expansion() {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        assert_eq!(expand_tilde("~/models"), home.join("models"));
        assert_eq!(expand_tilde("~"), home);
        assert_eq!(expand_tilde("/abs/~x"), PathBuf::from("/abs/~x"));
        let s = Settings {
            model_dirs: vec!["~/a".into(), " ".into(), "/b".into()],
            ..Settings::default()
        };
        assert_eq!(
            s.model_dirs_expanded(),
            vec![home.join("a"), PathBuf::from("/b")]
        );
    }
}
