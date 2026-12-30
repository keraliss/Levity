//! A Codex turn gets its own delegation budget. Never persist it on a session.
use crate::{mcp::normalize_agent, settings::Settings};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamChoice {
    pub helpers: Vec<String>,
    pub mode: Mode,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Economy,
    Balanced,
    Parallel,
}

#[derive(Default, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub eligible: Vec<String>,
    pub calls: Vec<Call>,
}

#[derive(serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Call {
    pub helper: String,
    #[serde(default)]
    pub model: Option<String>,
    pub prompt_chars: usize,
    pub elapsed_ms: Option<u64>,
    pub success: Option<bool>,
}

pub type Trace = std::sync::Arc<std::sync::Mutex<Report>>;

pub struct Budget {
    pub trace: Trace,
    questions: Vec<String>,
    root: PathBuf,
    remaining: Vec<&'static str>,
    limit: usize,
    economy: bool,
}

impl TeamChoice {
    pub fn route(
        mut self,
        settings: &Settings,
        root: &Path,
        available: impl Fn(&str) -> bool,
    ) -> (Budget, String) {
        self.helpers.retain(|id| {
            matches!(id.as_str(), "claude" | "agy")
                && crate::mcp::check_team(settings, id, root).is_ok()
                && available(id)
        });
        self.prepare(settings, root)
    }

    pub(crate) fn prepare(&self, settings: &Settings, root: &Path) -> (Budget, String) {
        let mut remaining = Vec::new();
        if settings.team_enabled {
            for id in ["claude", "agy"] {
                if self.helpers.iter().any(|h| h == id)
                    && crate::mcp::check_team(settings, id, root).is_ok()
                {
                    remaining.push(id);
                }
            }
        }
        let (limit, direction) = match self.mode {
            Mode::Economy => (1, "Work alone unless blocked. At most one helper."),
            Mode::Balanced => (
                2,
                "Delegate only independent work that saves time or resolves material uncertainty.",
            ),
            Mode::Parallel => (2, "Run independent investigations in parallel when useful."),
        };
        let instructions = if remaining.is_empty() {
            "This turn: work alone. Do not delegate.".to_owned()
        } else {
            let roles = match remaining.as_slice() {
                ["claude", "agy"] => {
                    "Prefer claude for architecture and dependencies, agy for independent testing and regression analysis. Respect explicit user choices."
                }
                _ => "Assign the single highest-value independent check.",
            };
            format!(
                "This turn: {direction} Handle simple tasks yourself. Split complex requests into dependencies and independent checks. Keep the critical path local. {roles} Use only Levity ask_agent, once per listed helper ({}), read-only. Choose model_tier fast for small tasks, standard for normal analysis, deep only for difficult reasoning. Economy always uses fast. Give each a distinct question, paths and relevant findings, not the transcript. Request a concise answer. Reconcile conflicting evidence against the code. You own all edits and verification. If a helper fails, continue locally and report gaps.",
                remaining.join(", ")
            )
        };
        (
            Budget {
                trace: std::sync::Arc::new(std::sync::Mutex::new(Report {
                    eligible: remaining.iter().map(|s| s.to_string()).collect(),
                    calls: Vec::new(),
                })),
                questions: Vec::new(),
                root: root.to_owned(),
                remaining,
                limit,
                economy: matches!(self.mode, Mode::Economy),
            },
            instructions,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tier {
    Fast,
    Standard,
    Deep,
}

impl Tier {
    pub fn claude(self) -> &'static str {
        match self {
            Self::Fast => "haiku",
            Self::Standard => "sonnet",
            Self::Deep => "opus",
        }
    }

    pub fn gemini<'a>(self, ids: impl Iterator<Item = &'a str>) -> Option<&'a str> {
        // Never cross provider families or silently promote a cheap task.
        let rank = match self {
            Self::Fast => 0,
            Self::Standard => 1,
            Self::Deep => 2,
        };
        ids.filter_map(|id| {
            if !id.starts_with("gemini-")
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            {
                return None;
            }
            let tier = if id.contains("helium") || id.contains("flash") || id.ends_with("-low") {
                0
            } else if id.ends_with("-high") || id.contains("pro") {
                2
            } else if id.contains("neon") || id.ends_with("-medium") {
                1
            } else {
                return None;
            };
            (tier <= rank).then_some((tier, id))
        })
        .max_by_key(|(tier, _)| *tier)
        .map(|(_, id)| id)
    }
}

impl Budget {
    pub fn tier(&self, requested: Option<&str>) -> Result<Tier, String> {
        let tier = match requested.unwrap_or("fast") {
            "fast" => Tier::Fast,
            "standard" => Tier::Standard,
            "deep" => Tier::Deep,
            _ => return Err("Invalid model tier".into()),
        };
        Ok(if self.economy { Tier::Fast } else { tier })
    }

    pub fn claim(
        &mut self,
        target: &str,
        cwd: &Path,
        edits: bool,
        prompt: &str,
    ) -> Result<(), String> {
        if edits || cwd != self.root {
            return Err("Team helpers must use plan mode in the current project root.".into());
        }
        if prompt.trim().is_empty() || prompt.chars().count() > 6000 {
            return Err("Send a focused question of 1–6000 characters.".into());
        }
        let target = normalize_agent(target);
        if self.limit == 0 || !self.remaining.iter().any(|id| Some(*id) == target) {
            return Err("Helper unavailable or already used this turn. Continue locally.".into());
        }
        let question = prompt.trim().to_owned();
        if self.questions.contains(&question) {
            return Err("Already delegated this question. Reuse its result.".into());
        }
        self.questions.push(question);
        self.remaining.retain(|id| Some(*id) != target);
        self.limit -= 1;
        Ok(())
    }
}

/// Keep conclusions as well as evidence, including partial replies on timeout.
pub fn compact_reply(text: String) -> String {
    if text.chars().count() <= 6000 {
        return text;
    }
    let head: String = text.chars().take(3500).collect();
    let tail = text.char_indices().rev().nth(2399).unwrap().0;
    format!("{head}\n[helper reply shortened]\n{}", &text[tail..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_routes_only_to_available_helpers_and_reuses_questions() {
        let choice = || TeamChoice {
            helpers: vec!["claude".into(), "agy".into()],
            mode: Mode::Parallel,
        };
        let root = Path::new("/work");
        let settings = Settings::default();
        let (mut one, rules) = choice().route(&settings, root, |id| id == "agy");
        assert!(!rules.contains("claude"));
        assert!(one.claim("claude", root, false, "Check it").is_err());
        let (mut both, rules) = choice().route(&settings, root, |_| true);
        assert!(rules.contains("architecture"));
        both.claim("claude", root, false, "Check it").unwrap();
        assert!(both.claim("agy", root, false, " Check it ").is_err());
        both.claim("agy", root, false, "Test it").unwrap();
        let (_, rules) = choice().route(&settings, root, |_| false);
        assert!(rules.contains("work alone"));
    }

    #[test]
    fn team_model_tiers_respect_cost_and_provider() {
        let ids = [
            "claude-opus-high",
            "gemini-4-neon-high",
            "gemini-4-neon-medium",
            "gemini-4-helium",
        ];
        for (tier, alias, i) in [
            (Tier::Fast, "haiku", 3),
            (Tier::Standard, "sonnet", 2),
            (Tier::Deep, "opus", 1),
        ] {
            assert_eq!(tier.claude(), alias);
            assert_eq!(tier.gemini(ids.into_iter()), Some(ids[i]));
        }
        assert_eq!(Tier::Fast.gemini(ids[..3].iter().copied()), None);
        assert_eq!(
            Tier::Deep.gemini(["claude-opus-high", "gemini-invalid"].into_iter()),
            None
        );
    }

    #[test]
    fn team_reply_preserves_unicode_and_conclusions() {
        let compact = compact_reply(format!("Start {} Done", "😀".repeat(7000)));
        assert!(compact.starts_with("Start ") && compact.ends_with(" Done"));
        assert!(compact.chars().count() <= 6000);
        assert_eq!(compact_reply("short".into()), "short");
    }

    #[test]
    fn team_budget_is_per_turn_and_rejects_edits_alias_reuse_and_wrong_root() {
        let choice = TeamChoice {
            helpers: vec!["claude".into(), "agy".into()],
            mode: Mode::Balanced,
        };
        let settings = Settings::default();
        let root = Path::new("/work");
        let (mut b, _) = choice.prepare(&settings, root);
        assert!(b.claim("agy", root, true, "test").is_err());
        assert!(b.claim("agy", Path::new("/other"), false, "test").is_err());
        assert!(b.claim("agy", root, false, &"x".repeat(6001)).is_err());
        assert!(b.claim("gemini", root, false, "test").is_ok());
        assert!(b.claim("agy", root, false, "test").is_err());
        assert!(b.claim("claude", root, false, "review").is_ok());
        let (mut fresh, _) = choice.prepare(&settings, root);
        assert!(fresh.claim("agy", root, false, "test").is_ok());
    }

    #[test]
    fn team_economy_and_global_exclusions_win() {
        let choice: TeamChoice =
            serde_json::from_str(r#"{"mode":"economy","helpers":["claude","agy","codex"]}"#)
                .unwrap();
        let mut settings = Settings::default();
        let root = Path::new("/work");
        let (mut b, _) = choice.prepare(&settings, root);
        assert_eq!(b.tier(Some("deep")).unwrap(), Tier::Fast);
        assert!(b.tier(Some("arbitrary")).is_err());
        assert!(b.claim("codex", root, false, "test").is_err());
        assert!(b.claim("claude", root, false, "review").is_ok());
        assert!(b.claim("agy", root, false, "test").is_err());
        settings.team_targets.insert("claude".into(), None);
        let (mut b, _) = choice.prepare(&settings, root);
        assert!(b.claim("claude", root, false, "test").is_err());
        settings.team_enabled = false;
        let (mut b, _) = choice.prepare(&settings, root);
        assert!(b.claim("agy", root, false, "test").is_err());
    }
}
