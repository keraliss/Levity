//! Periodic API price catalog fetched from LiteLLM's public JSON and cached locally.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

/// Refresh cached API rates automatically every 4 days.
pub const REFRESH_MS: u64 = 4 * 24 * 60 * 60 * 1000;
const PRICE_URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
const CACHE_FILE: &str = "api-prices.json";
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelRate {
    pub input: f64,
    pub cached: f64,
    pub output: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PriceCache {
    pub updated_at: u64,
    pub models: BTreeMap<String, ModelRate>,
}

pub fn is_stale(cache: &PriceCache, now_ms: u64) -> bool {
    cache.models.is_empty() || now_ms.saturating_sub(cache.updated_at) >= REFRESH_MS
}

fn strip_provider(key: &str) -> (&str, bool) {
    for prefix in ["anthropic/", "openai/", "gemini/", "google/", "vertex_ai/"] {
        if let Some(rest) = key.strip_prefix(prefix) {
            return (rest, true);
        }
    }
    (key, false)
}

fn is_relevant_model(name: &str) -> bool {
    if name.contains('/') || name.is_empty() {
        return false;
    }
    name.contains("claude")
        || name.starts_with("gpt-")
        || name.contains("codex")
        || name.starts_with("o1")
        || name.starts_with("o3")
        || name.starts_with("o4")
        || name.starts_with("gemini")
}

fn round_rate(per_token: f64) -> f64 {
    (per_token * 1_000_000.0 * 1_000_000.0).round() / 1_000_000.0
}

pub fn parse_litellm_prices(raw: &str, now_ms: u64) -> Result<PriceCache, String> {
    let root: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("Invalid price JSON: {e}"))?;
    let obj = root
        .as_object()
        .ok_or_else(|| "Expected JSON object for price catalog".to_string())?;

    let mut models = BTreeMap::new();
    let mut prefixed = BTreeMap::new();

    for (raw_key, entry) in obj {
        let Some(map) = entry.as_object() else {
            continue;
        };
        if let Some(mode) = map.get("mode").and_then(|v| v.as_str())
            && !matches!(mode, "chat" | "responses")
        {
            continue;
        }
        let lower = raw_key.trim().to_ascii_lowercase();
        let (name, had_prefix) = strip_provider(&lower);
        if !is_relevant_model(name) {
            continue;
        }
        let Some(in_tok) = map.get("input_cost_per_token").and_then(|v| v.as_f64()) else {
            continue;
        };
        let Some(out_tok) = map.get("output_cost_per_token").and_then(|v| v.as_f64()) else {
            continue;
        };
        if !in_tok.is_finite()
            || !out_tok.is_finite()
            || in_tok < 0.0
            || out_tok < 0.0
            || (in_tok == 0.0 && out_tok == 0.0)
        {
            continue;
        }
        let input = round_rate(in_tok);
        let output = round_rate(out_tok);
        let cached = map
            .get("cache_read_input_token_cost")
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(round_rate)
            .unwrap_or_else(|| {
                let factor = if name.starts_with("gemini") { 0.25 } else { 0.1 };
                round_rate(in_tok * factor)
            });
        let rate = ModelRate {
            input,
            cached,
            output,
        };
        if had_prefix {
            prefixed.entry(name.to_string()).or_insert(rate);
        } else {
            models.insert(name.to_string(), rate);
        }
    }

    for (name, rate) in prefixed {
        models.entry(name).or_insert(rate);
    }

    if models.is_empty() {
        return Err("No relevant model rates found in price catalog".into());
    }

    Ok(PriceCache {
        updated_at: now_ms,
        models,
    })
}

pub fn read_cache(dir: &Path) -> Option<PriceCache> {
    let bytes = fs::read(dir.join(CACHE_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn write_cache(dir: &Path, cache: &PriceCache) -> Result<(), String> {
    let bytes = serde_json::to_vec(cache).map_err(|e| e.to_string())?;
    crate::chat::write_private(&dir.join(CACHE_FILE), &bytes)
}

pub async fn load_or_refresh(dir: PathBuf, force: bool) -> Option<PriceCache> {
    let existing = read_cache(&dir);
    let now = crate::chat::now_ms();
    if !force
        && let Some(ref cache) = existing
        && !is_stale(cache, now)
    {
        return existing;
    }

    let client = reqwest::Client::builder()
        .timeout(FETCH_TIMEOUT)
        .user_agent("Levity")
        .build()
        .ok();
    if let Some(client) = client
        && let Ok(resp) = client.get(PRICE_URL).send().await
        && resp.status().is_success()
        && let Ok(body) = resp.text().await
        && let Ok(fresh) = parse_litellm_prices(&body, now)
    {
        let _ = write_cache(&dir, &fresh);
        return Some(fresh);
    }

    existing
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_relevant_chat_models_and_prefers_unprefixed() {
        let raw = r#"{
            "claude-sonnet-4-5": {
                "mode": "chat",
                "input_cost_per_token": 0.000003,
                "cache_read_input_token_cost": 0.0000003,
                "output_cost_per_token": 0.000015
            },
            "anthropic/claude-sonnet-4-5": {
                "mode": "chat",
                "input_cost_per_token": 0.000099,
                "output_cost_per_token": 0.000099
            },
            "openai/gpt-5.4": {
                "mode": "chat",
                "input_cost_per_token": 0.0000025,
                "output_cost_per_token": 0.000015
            },
            "gemini/gemini-2.5-pro": {
                "mode": "chat",
                "input_cost_per_token": 0.00000125,
                "output_cost_per_token": 0.00001
            },
            "text-embedding-3-large": {
                "mode": "embedding",
                "input_cost_per_token": 0.00000013,
                "output_cost_per_token": 0.0
            },
            "bedrock/claude-sonnet-4-5": {
                "mode": "chat",
                "input_cost_per_token": 0.000003,
                "output_cost_per_token": 0.000015
            }
        }"#;

        let cache = parse_litellm_prices(raw, 1000).unwrap();
        assert_eq!(cache.updated_at, 1000);
        assert_eq!(cache.models.len(), 3);
        assert_eq!(
            cache.models["claude-sonnet-4-5"],
            ModelRate {
                input: 3.0,
                cached: 0.3,
                output: 15.0
            }
        );
        assert_eq!(
            cache.models["gpt-5.4"],
            ModelRate {
                input: 2.5,
                cached: 0.25,
                output: 15.0
            }
        );
        assert_eq!(
            cache.models["gemini-2.5-pro"],
            ModelRate {
                input: 1.25,
                cached: 0.3125,
                output: 10.0
            }
        );
    }

    #[test]
    fn cache_roundtrip_and_staleness_window() {
        let dir = tempfile::tempdir().unwrap();
        let mut models = BTreeMap::new();
        models.insert(
            "gpt-5.4".into(),
            ModelRate {
                input: 2.5,
                cached: 0.25,
                output: 15.0,
            },
        );
        let cache = PriceCache {
            updated_at: 10_000,
            models,
        };
        write_cache(dir.path(), &cache).unwrap();
        let loaded = read_cache(dir.path()).unwrap();
        assert_eq!(loaded, cache);
        assert!(!is_stale(&loaded, 10_000 + REFRESH_MS - 1));
        assert!(is_stale(&loaded, 10_000 + REFRESH_MS));
    }
}
