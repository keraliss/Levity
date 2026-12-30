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

pub struct Budget {
    root: PathBuf,
    remaining: Vec<&'static str>,
    limit: usize,
}

impl TeamChoice {
    pub fn prepare(&self, settings: &Settings, root: &Path) -> (Budget, String) {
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
            format!(
                "This turn: {direction} Handle simple tasks yourself. Use only Levity ask_agent, once per listed helper ({}), read-only. Give each a distinct question, paths and relevant findings, not the transcript. Request a concise answer. You own all edits and verification. If a helper fails, continue locally and report gaps.",
                remaining.join(", ")
            )
        };
        (
            Budget {
                root: root.to_owned(),
                remaining,
                limit,
            },
            instructions,
        )
    }
}

impl Budget {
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
        assert!(b.claim("claude", root, false, "test").is_ok());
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
        assert!(b.claim("codex", root, false, "test").is_err());
        assert!(b.claim("claude", root, false, "test").is_ok());
        assert!(b.claim("agy", root, false, "test").is_err());
        settings.team_targets.insert("claude".into(), None);
        let (mut b, _) = choice.prepare(&settings, root);
        assert!(b.claim("claude", root, false, "test").is_err());
        settings.team_enabled = false;
        let (mut b, _) = choice.prepare(&settings, root);
        assert!(b.claim("agy", root, false, "test").is_err());
    }
}
