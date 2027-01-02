//! Whichever agent leads a chat gets its own delegation budget per message. Never persist it on a
//! session.
use crate::{
    crew::{Crew, Rights},
    mcp::normalize_agent,
    settings::Settings,
};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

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
const HELPERS: [&str; 4] = ["claude", "codex", "agy", "codex-api"];

const WRITING: &str = "You and your helpers all write in this project folder at the same time. A file has one writer at a time, and you decide who gets which:
- Split the job into parts that touch different files. Settle shared types and interfaces first.
- Hand out a part with ask_agent, allow_edits true and `files`: every file or folder that helper may change. It starts at once and you go on. Hand out all separate parts right away, then do your own.
- Do not touch a file you handed out until its helper is done. Levity refuses a part whose files somebody is still changing.
- Collect results with wait_agents. Then send fixes back or hand out the next part.
- Before you finish, collect every helper, read the combined diff, run the full checks and fix what does not fit together. Only you commit or open pull requests.
Without allow_edits a helper only reads and answers, for questions and reviews. Set background true to go on meanwhile. While you are in plan mode, helpers only read; once the plan is approved they can write.";

const READING: &str = "You may only read here, so your helpers only read too: use ask_agent without allow_edits for questions and reviews. Set background true to go on meanwhile, then collect the answers with wait_agents.";

pub type Trace = std::sync::Arc<std::sync::Mutex<Report>>;

pub struct Budget {
    pub trace: Trace,
    pub crew: Arc<Crew>,
    lead: String,
    questions: Vec<String>,
    root: PathBuf,
    helpers: Vec<&'static str>,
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
        rights: Rights,
        available: impl Fn(&str) -> bool,
    ) -> (Budget, String) {
        self.helpers.retain(|id| {
            HELPERS.contains(&id.as_str())
                && crate::mcp::check_team(settings, id, root).is_ok()
                && available(id)
        });
        self.prepare(lead, settings, root, rights)
    }

    pub(crate) fn prepare(
        &self,
        lead: &str,
        settings: &Settings,
        root: &Path,
        rights: Rights,
    ) -> (Budget, String) {
        let mut remaining = Vec::new();
        if settings.team_enabled {
            for id in HELPERS {
                if id != lead
                    && (id != "codex-api" || lead == "claude")
                    && self.helpers.iter().any(|h| h == id)
                    && crate::mcp::check_team(settings, id, root).is_ok()
                {
                    remaining.push(id);
                }
            }
        }
        let (limit, direction) = match self.mode {
            Mode::Economy => (
                1,
                "Work alone unless you are blocked or one part is clearly separate.",
            ),
            Mode::Balanced => (
                4,
                "Share the work when it splits into parts, or when a second opinion settles a real doubt.",
            ),
            Mode::Parallel => (
                8,
                "Share as much as splits cleanly: keep every helper busy with its own part while you do yours.",
            ),
        };
        let instructions = if remaining.is_empty() {
            "This turn: work alone. Do not delegate.".to_owned()
        } else {
            let strengths: Vec<_> = remaining
                .iter()
                .map(|id| match *id {
                    "claude" => "claude for architecture and wide changes",
                    "codex" => "codex for implementation and debugging",
                    "codex-api" => "codex-api bills the OpenAI API separately. Use only for tasks the user assigns to the API key. Use codex for the usual CLI login",
                    _ => "agy for tests, docs and self-contained parts",
                })
                .collect();
            let hosted = if self.hosted && remaining.contains(&"agy") {
                " agy can also run claude and gpt models on the Antigravity account: set hosted_family to claude, gpt, gemini or auto, and prefer it where it fits, to spare the other plans."
            } else {
                ""
            };
            let writing = if rights.write { WRITING } else { READING };
            format!(
                "You lead a team. Your helpers: {}. {direction} Do small jobs yourself.\n{writing}\n\
                 At most {limit} ask_agent calls for this message; the same helper can be used again. Good fits: {}. Respect explicit user choices.{hosted} model_tier: fast for small or mechanical work, standard for normal work, deep only for difficult work. Economy always uses fast.\n\
                 Set `title` to a few plain words, so the user sees who does what. Give a helper everything it needs in the prompt: goal, paths, agreed interfaces, relevant findings and how to check the result, not the transcript. If a helper fails, do its part yourself and say so. Never retry failures on another account.",
                remaining.join(", "),
                strengths.join(", "),
            )
        };
        (
            Budget {
                trace: std::sync::Arc::new(std::sync::Mutex::new(Report {
                    eligible: remaining.iter().map(|s| s.to_string()).collect(),
                    calls: Vec::new(),
                })),
                crew: Crew::new(rights),
                lead: lead.to_owned(),
                questions: Vec::new(),
                root: root.to_owned(),
                helpers: remaining,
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
        self.limit > 0 && self.helpers.iter().any(|id| Some(*id) == target)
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
        if real(cwd) != real(&self.root) {
            return Err("Team helpers work in the current project root.".into());
        }
        if edits && !self.crew.rights().write {
            return Err(
                "You may only read right now, so your helpers only read too. Ask without allow_edits."
                    .into(),
            );
        }
        let longest = if edits { 12_000 } else { 6000 };
        if prompt.trim().is_empty() || prompt.chars().count() > longest {
            return Err(format!("Send a focused request of 1–{longest} characters."));
        }
        if self.limit == 0 {
            return Err(
                "No ask_agent calls are left for this message. Continue on your own.".into(),
            );
        }
        if !self.offers(target) {
            return Err("This helper is not available here. Continue without it.".into());
        }
        let question = prompt.trim().to_owned();
        if self.questions.contains(&question) {
            return Err("Already delegated this question. Reuse its result.".into());
        }
        self.questions.push(question);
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
        let (mut one, rules) =
            choice().route("codex", &settings, root, Rights::ALL, |id| id == "agy");
        assert!(!rules.contains("claude"));
        assert!(one.claim("claude", root, false, "Check it").is_err());
        let (mut both, rules) = choice().route("codex", &settings, root, Rights::ALL, |_| true);
        assert!(rules.contains("architecture"));
        both.claim("claude", root, false, "Check it").unwrap();
        assert!(both.claim("agy", root, false, " Check it ").is_err());
        both.claim("agy", root, false, "Test it").unwrap();
        let (_, rules) = choice().route("codex", &settings, root, Rights::ALL, |_| false);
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
                let (mut budget, rules) =
                    choice(hosted).route(lead, &settings, root, Rights::ALL, |_| true);
                assert_eq!(budget.trace.lock().unwrap().eligible, helpers);
                assert!(rules.contains(&format!("helpers: {}.", helpers.join(", "))));
                assert!(budget.claim(lead, root, false, "Myself").is_err());
                assert!(budget.leads(lead, &root.join("src")));
                assert!(!budget.leads(lead, Path::new("/work-2")));
                budget.claim(helpers[0], root, false, "One").unwrap();
                budget.claim(helpers[1], root, false, "Two").unwrap();
                // Helpers can be used again until the allowance is gone.
                for i in 3..=8 {
                    budget
                        .claim(helpers[0], root, true, &format!("Part {i}"))
                        .unwrap();
                }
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
                .prepare(
                    "codex",
                    &Settings::default(),
                    Path::new("/work"),
                    Rights::ALL,
                )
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
    fn team_budget_is_per_turn_and_helpers_write_only_when_their_lead_may() {
        let choice = TeamChoice {
            hosted: false,
            helpers: vec!["claude".into(), "agy".into()],
            mode: Mode::Balanced,
        };
        let settings = Settings::default();
        let root = Path::new("/work");
        let (mut b, rules) = choice.prepare("codex", &settings, root, Rights::ALL);
        assert!(rules.contains("allow_edits true and `files`"));
        let reader = Rights {
            write: false,
            ..Rights::ALL
        };
        let (mut plan, rules) = choice.prepare("codex", &settings, root, reader);
        assert!(!rules.contains("allow_edits true"));
        assert!(plan.claim("agy", root, true, "test").is_err());
        assert!(plan.claim("agy", root, false, "test").is_ok());
        // The user approved the plan while the lead works.
        plan.crew.allow(Rights::ALL);
        assert!(plan.claim("agy", root, true, "build").is_ok());
        assert!(b.claim("agy", Path::new("/other"), false, "test").is_err());
        assert!(b.claim("agy", root, false, &"x".repeat(6001)).is_err());
        assert!(b.claim("gemini", root, false, "test").is_ok());
        assert!(b.claim("agy", root, false, "test").is_err());
        assert!(b.claim("claude", root, true, "build").is_ok());
        assert!(b.claim("claude", root, true, "fix").is_ok());
        assert!(b.claim("claude", root, true, "polish").is_ok());
        assert!(b.claim("claude", root, false, "one more").is_err());
        let (mut fresh, _) = choice.prepare("codex", &settings, root, Rights::ALL);
        assert!(fresh.claim("agy", root, false, "test").is_ok());
    }

    #[test]
    fn team_economy_and_global_exclusions_win() {
        let choice: TeamChoice =
            serde_json::from_str(r#"{"mode":"economy","helpers":["claude","agy","codex"]}"#)
                .unwrap();
        let mut settings = Settings::default();
        let root = Path::new("/work");
        let (mut b, _) = choice.prepare("codex", &settings, root, Rights::ALL);
        assert_eq!(b.tier(Some("deep")).unwrap(), Tier::Fast);
        assert!(b.tier(Some("arbitrary")).is_err());
        assert!(b.claim("codex", root, false, "test").is_err());
        assert!(b.claim("claude", root, false, "review").is_ok());
        assert!(b.claim("agy", root, false, "test").is_err());
        settings.team_targets.insert("claude".into(), None);
        let (mut b, _) = choice.prepare("codex", &settings, root, Rights::ALL);
        assert!(b.claim("claude", root, false, "test").is_err());
        settings.team_enabled = false;
        let (mut b, _) = choice.prepare("codex", &settings, root, Rights::ALL);
        assert!(b.claim("agy", root, false, "test").is_err());
    }
}
