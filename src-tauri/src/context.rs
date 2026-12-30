//! Keeps long conversations with the CLI agents from being read again in full at every step.
//!
//! An agent sends the whole conversation with each model call, so what a long one costs is mostly
//! its history. The CLIs summarize it by themselves, but late: near 365k tokens (Claude) and 244k
//! (Codex). Levity asks for it earlier, and before a break outlasts Claude's prompt cache, after
//! which the whole history has to be paid for again.

use crate::settings::Settings;
use std::{path::PathBuf, time::Duration};

/// Claude Code summarizes 33k tokens before this limit, so at about 200k. A model with a smaller
/// context window keeps its own limit.
const CLAUDE_WINDOW: u64 = 233_000;
const CLAUDE_VARIABLE: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
/// Codex summarizes at this size, or at 90 % of a smaller context window.
const CODEX_LIMIT: u64 = 150_000;
const CODEX_KEY: &str = "model_auto_compact_token_limit";

/// A smaller conversation is cheap enough to read again.
pub const WORTH_CONDENSING: u64 = 100_000;
/// Claude's cache lasts an hour, and the summary has to be written before that.
#[cfg(not(test))]
pub const BREAK: Duration = Duration::from_secs(50 * 60);
#[cfg(test)]
pub const BREAK: Duration = Duration::from_millis(200);
/// Later than this (the computer slept), the cache is gone and a summary would cost extra.
pub const TOO_LATE: Duration = Duration::from_secs(57 * 60);

pub const CONDENSE: &str = "/compact Keep everything needed to go on without asking again: the goals and exact instructions of the user, decisions and their reasons, file paths, names, commands, numbers and error messages that still matter, what is done and verified, and what is open.";
pub const CONDENSED: &str =
    "Summarized for the agent during your break, to save tokens. The full chat stays here.";

/// Whether the user set this limit themselves, in `file` below the home folder.
fn chosen(file: &str, key: &str) -> bool {
    std::env::var_os("HOME")
        .and_then(|home| std::fs::read_to_string(PathBuf::from(home).join(file)).ok())
        .is_some_and(|text| text.contains(key))
}

/// The variable for a `claude` process, unless the user has a limit of their own.
pub fn claude_env(settings: &Settings) -> Option<(&'static str, String)> {
    (settings.save_tokens
        && std::env::var_os(CLAUDE_VARIABLE).is_none()
        && !chosen(".claude/settings.json", "autoCompactWindow")
        && !chosen(".claude/settings.json", CLAUDE_VARIABLE))
    .then(|| (CLAUDE_VARIABLE, CLAUDE_WINDOW.to_string()))
}

/// The option for `codex exec`, unless the user has a limit of their own.
pub fn codex_option(settings: &Settings) -> Option<String> {
    (settings.save_tokens && !chosen(".codex/config.toml", CODEX_KEY))
        .then(|| format!("{CODEX_KEY}={CODEX_LIMIT}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_turns_it_off() {
        let off = Settings {
            save_tokens: false,
            ..Default::default()
        };
        assert_eq!(claude_env(&off), None);
        assert_eq!(codex_option(&off), None);
        // Settings from before this feature have it on.
        assert!(serde_json::from_str::<Settings>("{}").unwrap().save_tokens);
    }
}
