//! Whichever agent leads a chat gets its own delegation budget per message. Never persist it on a
//! session.
use crate::{mcp::normalize_agent, settings::Settings};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamChoice {
    pub helpers: Vec<String>,
    pub mode: Mode,
    #[serde(default)]
    pub hosted: bool,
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

/// Agents that can help another one. The lead of a chat is never its own helper.
const HELPERS: [&str; 3] = ["claude", "codex", "agy"];

pub type Trace = std::sync::Arc<std::sync::Mutex<Report>>;

pub struct Budget {
    pub trace: Trace,
    lead: String,
    questions: Vec<String>,
    root: PathBuf,
    remaining: Vec<&'static str>,
    limit: usize,
    economy: bool,
    hosted: bool,
}

impl TeamChoice {
    pub fn route(
        mut self,
        lead: &str,
        settings: &Settings,
        root: &Path,
        available: impl Fn(&str) -> bool,
    ) -> (Budget, String) {
        self.helpers.retain(|id| {
            HELPERS.contains(&id.as_str())
                && crate::mcp::check_team(settings, id, root).is_ok()
                && available(id)
        });
        self.prepare(lead, settings, root)
    }

    pub(crate) fn prepare(&self, lead: &str, settings: &Settings, root: &Path) -> (Budget, String) {
        let mut remaining = Vec::new();
        if settings.team_enabled {
            for id in HELPERS {
                if id != lead
                    && self.helpers.iter().any(|h| h == id)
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
            let roles = if self.hosted && remaining.contains(&"agy") {
                "Prefer agy for the first independent check. Set hosted_family to claude for architecture, gpt for independent reasoning, gemini when explicitly requested or auto for best tier fit. These run through Antigravity. Reserve the other helpers for a distinct second check or explicit requests. Never retry failures on another account.".to_owned()
            } else if remaining.len() == 1 {
                "Assign the single highest-value independent check.".to_owned()
            } else {
                let strengths: Vec<_> = remaining
                    .iter()
                    .map(|id| match *id {
                        "claude" => "claude for architecture and dependencies",
                        "codex" => "codex for implementation correctness and debugging",
                        _ => "agy for independent testing and regression analysis",
                    })
                    .collect();
                format!(
                    "Prefer {}. Respect explicit user choices.",
                    strengths.join(", ")
                )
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
                lead: lead.to_owned(),
                questions: Vec::new(),
                root: root.to_owned(),
                remaining,
                limit,
                hosted: self.hosted,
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Family {
    Auto,
    Gemini,
    Claude,
    Gpt,
}

impl Budget {
    pub fn family(&self, target: &str, requested: Option<&str>) -> Result<Family, String> {
        if normalize_agent(target) != Some("agy") {
            return if requested.is_none() {
                Ok(Family::Gemini)
            } else {
                Err("hosted_family requires the agy helper.".into())
            };
        }
        match requested {
            None | Some("auto") => Ok(if self.hosted {
                Family::Auto
            } else {
                Family::Gemini
            }),
            Some("gemini") => Ok(Family::Gemini),
            Some("claude") if self.hosted => Ok(Family::Claude),
            Some("gpt") if self.hosted => Ok(Family::Gpt),
            _ => Err("Hosted model family is unavailable for this project.".into()),
        }
    }
}

impl Tier {
    /// Codex keeps the user's default model; the tier sets how hard it thinks.
    pub fn codex_effort(self) -> &'static str {
        match self {
            Self::Fast => "low",
            Self::Standard => "medium",
            Self::Deep => "high",
        }
    }

    pub fn claude(self) -> &'static str {
        match self {
            Self::Fast => "haiku",
            Self::Standard => "sonnet",
            Self::Deep => "opus",
        }
    }

    pub fn antigravity<'a>(
        self,
        family: Family,
        ids: impl Iterator<Item = &'a str>,
    ) -> Option<&'a str> {
        // Explicit families stay pinned. Auto prefers hosted models at equal tier.
        let rank = match self {
            Self::Fast => 0,
            Self::Standard => 1,
            Self::Deep => 2,
        };
        ids.filter_map(|id| {
            if !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            {
                return None;
            }
            let has = |part: &str| id.split(['-', '_']).any(|token| token == part);
            let (kind, tier) = if id.starts_with("claude-") {
                (
                    Family::Claude,
                    if has("opus") {
                        2
                    } else if has("sonnet") {
                        1
                    } else if has("haiku") {
                        0
                    } else {
                        return None;
                    },
                )
            } else if id.starts_with("gpt-") || id.starts_with("openai-gpt-") {
                (
                    Family::Gpt,
                    if has("high") || has("pro") {
                        2
                    } else if has("mini") || has("nano") {
                        0
                    } else if has("oss") || has("medium") || has("codex") {
                        1
                    } else {
                        return None;
                    },
                )
            } else if id.starts_with("gemini-") {
                (
                    Family::Gemini,
                    if has("high") || has("pro") {
                        2
                    } else if has("helium") || has("flash") || has("low") {
                        0
                    } else if has("neon") || has("medium") {
                        1
                    } else {
                        return None;
                    },
                )
            } else {
                return None;
            };
            (tier <= rank && (family == Family::Auto || family == kind))
                .then_some(((tier, kind != Family::Gemini), id))
        })
        .max_by_key(|(score, _)| *score)
        .map(|(_, id)| id)
    }
}

/// The same folder, however its path is written (`/tmp` and `/private/tmp`, a trailing `/.`).
fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

impl Budget {
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// True for the running message of `lead` in the project that contains `cwd`.
    pub fn leads(&self, lead: &str, cwd: &Path) -> bool {
        self.lead == lead && real(cwd).starts_with(real(&self.root))
    }

    pub fn offers(&self, target: &str) -> bool {
        let target = normalize_agent(target);
        self.limit > 0 && self.remaining.iter().any(|id| Some(*id) == target)
    }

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
        if edits || real(cwd) != real(&self.root) {
            return Err("Team helpers must use plan mode in the current project root.".into());
        }
        if prompt.trim().is_empty() || prompt.chars().count() > 6000 {
            return Err("Send a focused question of 1–6000 characters.".into());
        }
        if !self.offers(target) {
            return Err("Helper unavailable or already used this turn. Continue locally.".into());
        }
        let question = prompt.trim().to_owned();
        if self.questions.contains(&question) {
            return Err("Already delegated this question. Reuse its result.".into());
        }
        self.questions.push(question);
        let target = normalize_agent(target);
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
            hosted: false,
            helpers: vec!["claude".into(), "agy".into()],
            mode: Mode::Parallel,
        };
        let root = Path::new("/work");
        let settings = Settings::default();
        let (mut one, rules) = choice().route("codex", &settings, root, |id| id == "agy");
        assert!(!rules.contains("claude"));
        assert!(one.claim("claude", root, false, "Check it").is_err());
        let (mut both, rules) = choice().route("codex", &settings, root, |_| true);
        assert!(rules.contains("architecture"));
        both.claim("claude", root, false, "Check it").unwrap();
        assert!(both.claim("agy", root, false, " Check it ").is_err());
        both.claim("agy", root, false, "Test it").unwrap();
        let (_, rules) = choice().route("codex", &settings, root, |_| false);
        assert!(rules.contains("work alone"));
    }

    #[test]
    fn every_agent_can_lead_the_others_but_never_itself() {
        let choice = |hosted| TeamChoice {
            hosted,
            helpers: ["claude", "codex", "agy"].map(String::from).to_vec(),
            mode: Mode::Parallel,
        };
        let root = Path::new("/work");
        let settings = Settings::default();
        for (lead, helpers) in [
            ("claude", vec!["codex", "agy"]),
            ("codex", vec!["claude", "agy"]),
            ("agy", vec!["claude", "codex"]),
            ("local", vec!["claude", "codex", "agy"]),
        ] {
            for hosted in [false, true] {
                let (mut budget, rules) = choice(hosted).route(lead, &settings, root, |_| true);
                assert_eq!(budget.trace.lock().unwrap().eligible, helpers);
                assert!(rules.contains(&format!("({})", helpers.join(", "))));
                assert!(budget.claim(lead, root, false, "Myself").is_err());
                assert!(budget.leads(lead, &root.join("src")));
                assert!(!budget.leads(lead, Path::new("/work-2")));
                budget.claim(helpers[0], root, false, "One").unwrap();
                budget.claim(helpers[1], root, false, "Two").unwrap();
                assert!(helpers.iter().all(|id| !budget.offers(id)));
            }
        }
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
            assert_eq!(
                tier.antigravity(Family::Gemini, ids.into_iter()),
                Some(ids[i])
            );
        }
        assert_eq!(
            Tier::Fast.antigravity(Family::Gemini, ids[..3].iter().copied()),
            None
        );
        assert_eq!(
            Tier::Deep.antigravity(
                Family::Gemini,
                ["claude-opus-high", "gemini-invalid"].into_iter()
            ),
            None
        );
    }

    #[test]
    fn team_hosted_routing_requires_permission_and_never_upgrades() {
        let choice = |hosted| TeamChoice {
            hosted,
            helpers: vec!["agy".into()],
            mode: Mode::Balanced,
        };
        let prepare = |hosted| {
            choice(hosted)
                .prepare("codex", &Settings::default(), Path::new("/work"))
                .0
        };
        let off = prepare(false);
        assert!(off.family("agy", Some("claude")).is_err());
        assert_eq!(off.family("agy", None).unwrap(), Family::Gemini);
        let on = prepare(true);
        assert!(on.family("claude", Some("claude")).is_err());
        let ids = [
            "claude-opus-5-high",
            "claude-sonnet-5-medium",
            "gpt-oss-120b",
            "gemini-4-neon-medium",
        ];
        let pick = |tier: Tier, f| tier.antigravity(on.family("agy", f).unwrap(), ids.into_iter());
        assert_eq!(pick(Tier::Standard, Some("claude")), Some(ids[1]));
        assert_eq!(pick(Tier::Standard, Some("gpt")), Some(ids[2]));
        assert_eq!(pick(Tier::Deep, None), Some(ids[0]));
        assert_eq!(pick(Tier::Fast, None), None);
        assert_eq!(pick(Tier::Fast, Some("claude")), None);
        assert_eq!(
            Tier::Standard.antigravity(Family::Claude, ["gpt-oss-120b"].into_iter()),
            None
        );
        assert_eq!(
            Tier::Standard.antigravity(Family::Auto, ["gemini-4-neon-medium"].into_iter()),
            Some(ids[3])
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
            hosted: false,
            helpers: vec!["claude".into(), "agy".into()],
            mode: Mode::Balanced,
        };
        let settings = Settings::default();
        let root = Path::new("/work");
        let (mut b, _) = choice.prepare("codex", &settings, root);
        assert!(b.claim("agy", root, true, "test").is_err());
        assert!(b.claim("agy", Path::new("/other"), false, "test").is_err());
        assert!(b.claim("agy", root, false, &"x".repeat(6001)).is_err());
        assert!(b.claim("gemini", root, false, "test").is_ok());
        assert!(b.claim("agy", root, false, "test").is_err());
        assert!(b.claim("claude", root, false, "review").is_ok());
        let (mut fresh, _) = choice.prepare("codex", &settings, root);
        assert!(fresh.claim("agy", root, false, "test").is_ok());
    }

    #[test]
    fn team_economy_and_global_exclusions_win() {
        let choice: TeamChoice =
            serde_json::from_str(r#"{"mode":"economy","helpers":["claude","agy","codex"]}"#)
                .unwrap();
        let mut settings = Settings::default();
        let root = Path::new("/work");
        let (mut b, _) = choice.prepare("codex", &settings, root);
        assert_eq!(b.tier(Some("deep")).unwrap(), Tier::Fast);
        assert!(b.tier(Some("arbitrary")).is_err());
        assert!(b.claim("codex", root, false, "test").is_err());
        assert!(b.claim("claude", root, false, "review").is_ok());
        assert!(b.claim("agy", root, false, "test").is_err());
        settings.team_targets.insert("claude".into(), None);
        let (mut b, _) = choice.prepare("codex", &settings, root);
        assert!(b.claim("claude", root, false, "test").is_err());
        settings.team_enabled = false;
        let (mut b, _) = choice.prepare("codex", &settings, root);
        assert!(b.claim("agy", root, false, "test").is_err());
    }
}
