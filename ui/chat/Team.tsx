import { useState, useSyncExternalStore, useEffect, useRef } from "react";
import { Users } from "lucide-react";
import { mcpBridgeInfo, type ChatAgent, type Settings } from "../chatApi";
import { Popover } from "../Popover";
import "./team.css";

import {
  members,
  read,
  restrict,
  type Choice,
  type Project,
} from "./teamPolicy";
const memberNames: Record<string, string> = {
  claude: "Claude Code · direct",
  codex: "Codex",
  "codex-api": "Codex · API (pay per use)",
  agy: "Antigravity",
};
const strategies: Record<Choice["mode"], string> = {
  economy:
    "Works alone unless it gets stuck or one part is clearly separate. Always picks a small, fast model. Uses the least of your limits.",
  balanced:
    "Shares the work when it splits into parts, or asks when something is unclear. Picks a stronger model for harder parts.",
  parallel:
    "Splits as much as it can, so everyone builds a part at the same time. Uses the most of your limits.",
};
const event = "levity-team-change";
function subscribe(cb: () => void) {
  window.addEventListener(event, cb);
  window.addEventListener("storage", cb);
  return () => {
    window.removeEventListener(event, cb);
    window.removeEventListener("storage", cb);
  };
}
/** The project's team as `lead` sees it: everyone else in it can help. */
export function useTeam(
  path: string | undefined,
  settings: Settings | null,
  lead: ChatAgent,
) {
  const key = "levity.team." + path;
  const raw = useSyncExternalStore(
    subscribe,
    () => (path ? localStorage.getItem(key) : null),
    () => null,
  );
  const project = read(raw);
  const [solo, setSolo] = useState<string>();
  const once = !!path && solo === path;
  const allowed = settings?.teamEnabled !== false;
  const showApi = lead === "claude" && !!settings?.codexKeyRef;
  const eligible = (id: string) => {
    if (id === "codex-api" && !showApi) return false;
    const rule = settings?.teamTargets?.[id];
    return rule === undefined || rule === path;
  };
  function update(change: Partial<Project>) {
    localStorage.setItem(
      key,
      JSON.stringify({ ...read(localStorage.getItem(key)), ...change }),
    );
    window.dispatchEvent(new Event(event));
  }
  const helpers =
    allowed && project.enabled
      ? project.helpers.filter((id) => id !== lead && eligible(id))
      : [];
  function take(): Choice | undefined {
    if (!path) return;
    if (once) setSolo(undefined);
    return {
      helpers: once ? [] : helpers,
      mode: project.mode,
      ...(project.hosted && !once && helpers.includes("agy")
        ? { hosted: true }
        : {}),
    };
  }
  return {
    lead,
    showApi,
    project,
    update,
    eligible,
    allowed,
    once,
    toggle: () => setSolo(once ? undefined : path),
    take,
    restrict: (choice: Choice) =>
      restrict(choice, read(localStorage.getItem(key))),
    helpers,
  };
}

export function TeamSwitch({
  label,
  checked,
  disabled,
  onChange,
}: {
  label: string;
  checked: boolean;
  disabled?: boolean;
  onChange: (next: boolean) => void;
}) {
  return (
    <button
      type="button"
      role="switch"
      className="team-switch"
      aria-checked={checked}
      disabled={disabled}
      onClick={() => onChange(!checked)}
    >
      <span>{label}</span>
      <i aria-hidden="true" />
    </button>
  );
}

export function Team({
  team,
  name,
  working,
  save,
}: {
  team: ReturnType<typeof useTeam>;
  /** Display name of the leading agent. */
  name: string;
  /** Helpers at work right now. */
  working: number;
  save: (change: Partial<Settings>) => Promise<unknown>;
}) {
  const [saving, setSaving] = useState(false);
  const [open, setOpen] = useState(false);
  const [available, setAvailable] = useState<string[]>();
  const ref = useRef<HTMLDivElement>(null);
  const { allowed, once, project, eligible, helpers, update } = team;
  useEffect(() => {
    if (!open) return;
    let live = true;
    setAvailable(undefined);
    mcpBridgeInfo()
      .then((info) => {
        if (live)
          setAvailable(
            info.running
              ? info.agents.filter((a) => a.available).map((a) => a.id)
              : [],
          );
      })
      .catch(() => {
        if (live) setAvailable([]);
      });
    return () => {
      live = false;
    };
  }, [open]);
  return (
    <div ref={ref} className="team-control">
      <button
        type="button"
        className="tool-button"
        aria-label="Team Mode"
        aria-expanded={open}
        title={
          working
            ? `${working} ${working === 1 ? "helper is" : "helpers are"} working`
            : `Team Mode: ${name} leads`
        }
        onClick={() => setOpen(!open)}
      >
        <Users size={14} />
        {working ? (
          <span className="team-busy">{working} working</span>
        ) : !allowed || !project.enabled ? (
          "Off"
        ) : once || !helpers.length ? (
          "Solo"
        ) : (
          <>
            <span className="team-word">Team</span> {helpers.length}
          </>
        )}
      </button>
      {open && (
        <Popover
          anchor={ref}
          limit={600}
          onClose={() => setOpen(false)}
          role="group"
          aria-label={`${name} team`}
          className="team-options"
        >
          <strong>Team Mode</strong>
          <TeamSwitch
            label="All projects"
            checked={allowed}
            disabled={saving}
            onChange={async (teamEnabled) => {
              setSaving(true);
              try {
                await save({ teamEnabled });
              } finally {
                setSaving(false);
              }
            }}
          />
          <TeamSwitch
            label="This project"
            checked={allowed && project.enabled}
            disabled={!allowed || saving}
            onChange={(enabled) => update({ enabled })}
          />
          {allowed && project.enabled ? (
            <>
              <p>
                {name} splits the work and gives these agents their own parts.
                They all write at the same time, never two in the same file.{" "}
                {team.showApi
                  ? "Tell Claude which tasks should use the API key."
                  : "Each uses its own plan limits."}
              </p>
              {members
                .filter(
                  (id) =>
                    id !== team.lead && (id !== "codex-api" || team.showApi),
                )
                .map((id) => {
                  const locked = !eligible(id);
                  const missing = available && !available.includes(id);
                  return (
                    <TeamSwitch
                      key={id}
                      label={
                        memberNames[id] +
                        (locked
                          ? " · Restricted"
                          : missing
                            ? " · Unavailable"
                            : "")
                      }
                      checked={helpers.includes(id)}
                      disabled={
                        locked ||
                        (!helpers.includes(id) && !available?.includes(id))
                      }
                      onChange={(on) =>
                        update({
                          helpers: on
                            ? [...project.helpers, id]
                            : project.helpers.filter((h) => h !== id),
                        })
                      }
                    />
                  );
                })}
              {helpers.includes("agy") && (
                <>
                  <TeamSwitch
                    label="Claude & GPT through Antigravity"
                    checked={project.hosted === true}
                    onChange={(hosted) => update({ hosted })}
                  />
                  <p>
                    {project.hosted
                      ? "Antigravity may answer with Claude or GPT instead of Gemini. This uses your Antigravity limits, not your Claude or Codex plan. After that, your Google credit settings apply."
                      : "Antigravity answers with Gemini only."}
                  </p>
                </>
              )}
              {!helpers.some((id) => available?.includes(id)) && available && (
                <p>No helpers available. {name} will work alone.</p>
              )}
              <strong>How much help</strong>
              <select
                aria-label="Team strategy"
                value={project.mode}
                onChange={(e) =>
                  update({ mode: e.target.value as Choice["mode"] })
                }
              >
                <option value="balanced">Balanced · up to 4 tasks</option>
                <option value="economy">Economy · 1 task at most</option>
                <option value="parallel">Parallel · up to 8 tasks</option>
              </select>
              <p>{strategies[project.mode]}</p>
              <TeamSwitch
                label="Solo for next message"
                checked={once}
                onChange={team.toggle}
              />
            </>
          ) : (
            <p>
              {allowed
                ? `${name} works alone in this project.`
                : "Delegation is off across Levity. Project choices are saved."}
            </p>
          )}
        </Popover>
      )}
    </div>
  );
}
