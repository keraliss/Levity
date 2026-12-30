import { useState, useSyncExternalStore, useEffect, useRef } from "react";
import { Users } from "lucide-react";
import { mcpBridgeInfo, type Settings } from "../chatApi";
import "./team.css";

import { read, restrict, type Choice, type Project } from "./teamPolicy";
const event = "levity-team-change";
function subscribe(cb: () => void) {
  window.addEventListener(event, cb);
  window.addEventListener("storage", cb);
  return () => {
    window.removeEventListener(event, cb);
    window.removeEventListener("storage", cb);
  };
}
export function useTeam(path: string | undefined, settings: Settings | null) {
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
  const eligible = (id: string) => {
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
    allowed && project.enabled ? project.helpers.filter(eligible) : [];
  function take(): Choice | undefined {
    if (!path) return;
    if (once) setSolo(undefined);
    return { helpers: once ? [] : helpers, mode: project.mode };
  }
  return {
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

export function Team({ team }: { team: ReturnType<typeof useTeam> }) {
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
    const close = (e: PointerEvent) => {
      if (!ref.current?.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("pointerdown", close);
    return () => {
      live = false;
      document.removeEventListener("pointerdown", close);
    };
  }, [open]);
  return (
    <div
      ref={ref}
      className="team-control"
      onKeyDown={(e) => {
        if (open && e.key === "Escape") {
          e.stopPropagation();
          setOpen(false);
          ref.current?.querySelector("button")?.focus();
        }
      }}
    >
      <button
        type="button"
        className="tool-button"
        aria-label="Team Mode"
        aria-expanded={open}
        title="Team Mode for Codex"
        onClick={() => setOpen(!open)}
      >
        <Users size={14} />
        {!allowed || !project.enabled
          ? "Off"
          : once
            ? "Solo"
            : helpers.length
              ? "Team " + helpers.length
              : "Team"}
      </button>
      {open && (
        <div role="group" aria-label="Codex team" className="team-options">
          <strong>Codex team</strong>
          {!allowed ? (
            <p>Delegation is off in Settings → Models.</p>
          ) : (
            <>
              <label>
                <input
                  type="checkbox"
                  checked={project.enabled}
                  onChange={(e) => update({ enabled: e.target.checked })}
                />
                Team Mode for this project
              </label>
              <p>
                Choose who can receive project context and use quota for
                read-only tasks. Codex handles simple requests alone.
              </p>
              {["claude", "agy"].map((id) => {
                const locked = !eligible(id);
                const missing = available && !available.includes(id);
                return (
                  <label key={id}>
                    <input
                      type="checkbox"
                      checked={helpers.includes(id)}
                      disabled={
                        !project.enabled ||
                        locked ||
                        (!helpers.includes(id) && (!available || missing))
                      }
                      onChange={(e) =>
                        update({
                          helpers: e.target.checked
                            ? [...project.helpers, id]
                            : project.helpers.filter((h) => h !== id),
                        })
                      }
                    />
                    {id === "agy" ? "Gemini" : "Claude"}{" "}
                    {locked
                      ? " · Restricted by settings"
                      : missing
                        ? " · Unavailable"
                        : ""}
                  </label>
                );
              })}
              <select
                aria-label="Team strategy"
                disabled={!project.enabled}
                value={project.mode}
                onChange={(e) =>
                  update({ mode: e.target.value as Choice["mode"] })
                }
              >
                <option value="balanced">Balanced</option>
                <option value="economy">Economy · one helper</option>
                <option value="parallel">Prefer parallel work</option>
              </select>
              <label>
                <input type="checkbox" checked={once} onChange={team.toggle} />
                Solo for next message
              </label>
            </>
          )}
        </div>
      )}
    </div>
  );
}
