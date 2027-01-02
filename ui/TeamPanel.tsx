import { useEffect, useState } from "react";
import { ChevronRight, Square, Users, X } from "lucide-react";
import type { ChatAgent, ChatState, TeamHelper } from "./chatApi";
import { duration } from "./chat/Activity";
import { agentNames } from "./chat/ChatPanel";
import { Markdown } from "./chat/markdown";
import { helpersWorking, type TeamView } from "./teamView";
import "./team-panel.css";

const names: Record<string, string> = {
  ...agentNames,
  "codex-api": "Codex · API",
};
const ended = { completed: "Done", failed: "Failed", stopped: "Stopped" };

export type ShownTeam = {
  /** Tab of the lead. */
  id: number;
  title: string;
  agent: ChatAgent;
  state: ChatState;
  /** Its chat is on screen. */
  active: boolean;
  view: TeamView;
};

function HelperRow({
  helper: h,
  now,
  onStop,
}: {
  helper: TeamHelper;
  now: number;
  onStop: () => Promise<unknown>;
}) {
  const [open, setOpen] = useState(false);
  const [stopping, setStopping] = useState(false);
  const name = names[h.helper] ?? h.helper;
  const busy = h.status === "running";
  return (
    <li className={`team-row ${h.status}`}>
      <div className="team-line">
        <button
          type="button"
          className="team-member"
          aria-expanded={open}
          title={open ? "Hide details" : "Show files and report"}
          onClick={() => setOpen(!open)}
        >
          <i
            className={`agent-dot ${h.helper} ${busy ? "state-working" : ""}`}
          />
          <span className="team-text">
            <b>{h.title || name}</b>
            <small>
              {name} ·{" "}
              {h.status !== "running"
                ? ended[h.status]
                : stopping
                  ? "Stopping…"
                  : (h.activity ?? "Getting started")}
            </small>
          </span>
          <time>{duration((h.endedAt ?? now) - h.startedAt)}</time>
          <ChevronRight size={12} className="team-chevron" />
        </button>
        {busy && h.canStop && (
          <button
            type="button"
            className="team-stop"
            aria-label={`Stop ${name}: ${h.title}`}
            title={`Stop ${name}`}
            disabled={stopping}
            onClick={() => {
              setStopping(true);
              onStop().catch(() => setStopping(false));
            }}
          >
            <Square size={9} fill="currentColor" />
          </button>
        )}
      </div>
      {open && (
        <div className="team-details">
          <p>
            {h.files ? (
              <>
                {busy ? "Changes only " : "Was given "}
                <code>{h.files}</code>
              </>
            ) : (
              "Reads only, changes nothing"
            )}
            {h.model ? ` · ${h.model}` : ""}
          </p>
          {h.report ? (
            <div className="team-report">
              <Markdown text={h.report} />
            </div>
          ) : (
            <p>The report appears here when {name} is done.</p>
          )}
        </div>
      )}
    </li>
  );
}

/** Who in the team is doing what, right now. */
export function TeamPanel({
  teams,
  onShow,
  onStop,
  onClear,
}: {
  teams: ShownTeam[];
  onShow: (tab: number) => void;
  onStop: (session: string, helper: string) => Promise<unknown>;
  onClear: (tab: number) => void;
}) {
  const live = teams.some((t) => helpersWorking(t.view));
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!live) return;
    setNow(Date.now());
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [live]);
  return teams.map((team) => {
    const { helpers } = team.view;
    const busy = helpersWorking(team.view);
    const leads = team.state === "working" || team.state === "waiting";
    const bad = helpers.filter(
      (h) => h.status === "failed" || h.status === "stopped",
    ).length;
    return (
      <section
        key={team.id}
        className={`team-panel ${busy ? "live" : ""}`}
        aria-label={`Team of ${team.title}`}
      >
        <div className="team-head">
          <Users size={13} />
          <strong>Team</strong>
          <span role="status">
            {busy
              ? `${busy} of ${helpers.length} ${helpers.length === 1 ? "helper" : "helpers"} working`
              : bad
                ? `${helpers.length - bad} done, ${bad} not finished`
                : helpers.length === 1
                  ? "Helper done"
                  : `All ${helpers.length} helpers done`}
          </span>
          {!busy && !leads && (
            <button
              type="button"
              aria-label="Hide this team"
              title="Hide"
              onClick={() => onClear(team.id)}
            >
              <X size={12} />
            </button>
          )}
        </div>
        <ul>
          <li className="team-row lead">
            <button
              type="button"
              className="team-member"
              title={team.active ? "Leads this team" : "Show this chat"}
              disabled={team.active}
              onClick={() => onShow(team.id)}
            >
              <i
                className={`agent-dot ${team.agent} ${leads ? `state-${team.state}` : ""}`}
              />
              <span className="team-text">
                <b>
                  {team.title} <em>Lead</em>
                </b>
                <small>
                  {team.state === "waiting"
                    ? "Waiting for your answer"
                    : team.state === "error"
                      ? "Stopped by an error"
                      : leads
                        ? team.view.lead
                        : "Done"}
                </small>
              </span>
            </button>
          </li>
          {helpers.map((h) => (
            <HelperRow
              key={h.id}
              helper={h}
              now={now}
              onStop={() => onStop(team.view.session, h.id)}
            />
          ))}
        </ul>
      </section>
    );
  });
}
