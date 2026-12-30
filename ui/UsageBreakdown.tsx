import { useState } from "react";
import { UsageHelp } from "./UsageHelp";
import {
  agentName,
  byHour,
  count,
  displayValue,
  duration,
  folderName,
  formatUsd,
  group,
  highlights,
  metrics,
  modelName,
  projectName,
  simulatedApiValue,
  tokens,
  type Metric,
  type Turn,
} from "./usageMetrics";

/** The parts of `rows` by agent, largest first. */
function byAgent(rows: Turn[], metric: Metric) {
  return group(rows, (t) => t.agent)
    .map(([id, turns]) => ({
      id,
      name: agentName(turns[0]),
      value: metrics[metric](turns),
    }))
    .sort((a, b) => (b.value ?? -1) - (a.value ?? -1));
}

function AgentBar({ rows, metric }: { rows: Turn[]; metric: Metric }) {
  return (
    <span className="agent-bar" aria-hidden="true">
      {byAgent(rows, metric).map(
        (a) =>
          !!a.value && (
            <i
              key={a.id}
              style={{
                flexGrow: a.value,
                background: `var(--dot-${a.id})`,
              }}
            />
          ),
      )}
    </span>
  );
}

/** What the usage would have cost at API prices, and which agent it came from. */
export function ValueCard({
  rows,
  updatedAt,
}: {
  rows: Turn[];
  updatedAt?: number;
}) {
  const value = simulatedApiValue(rows);
  return (
    <div className="usage-value-card">
      <div className="usage-line">
        <span>
          Estimated API value <UsageHelp topic="API value" />
        </span>
        <b>{formatUsd(value.total)}</b>
      </div>
      <AgentBar rows={rows} metric="API value" />
      <div className="value-agents">
        {byAgent(rows, "API value").map((a) => (
          <span key={a.id}>
            <i style={{ background: `var(--dot-${a.id})` }} />
            {a.name} <b>{formatUsd(a.value)}</b>
          </span>
        ))}
      </div>
      <p>
        {value.planTotal != null &&
          `${formatUsd(value.planTotal)} covered by plans · `}
        {value.unknownTotal != null &&
          `${formatUsd(value.unknownTotal)} with unknown payment · `}
        {count(value.priced)} of {count(rows.length)}{" "}
        {rows.length === 1 ? "request" : "requests"} at standard API rates ·{" "}
        {updatedAt
          ? "rates updated " +
            new Date(updatedAt).toLocaleDateString(undefined, {
              month: "short",
              day: "numeric",
            })
          : "built-in rates"}
        {value.assumed > 0 &&
          ` · ${count(value.assumed)} without a model name, at a typical rate for the agent`}
      </p>
    </div>
  );
}

export function Highlights({ rows, api }: { rows: Turn[]; api: boolean }) {
  return (
    <div className="usage-highlights">
      {highlights(rows, api ? "API cost" : "API value").map((h) => (
        <div key={h.label}>
          <span>{h.label}</span>
          <b>{h.value}</b>
          <small>{h.note}</small>
        </div>
      ))}
    </div>
  );
}

const views = {
  Projects: projectName,
  Agents: agentName,
  Models: modelName,
  Conversations: (t: Turn) => t.session,
};
type View = keyof typeof views;
const SHOWN = 8;

/** Every number for each project, agent, model or conversation, sorted by the chosen measure. */
export function Breakdown({
  rows,
  metric,
  api,
}: {
  rows: Turn[];
  metric: Metric;
  api: boolean;
}) {
  const [view, setView] = useState<View>("Projects");
  const [all, setAll] = useState(false);
  const cost: Metric = api ? "API cost" : "API value";
  const measure = metrics[metric];
  const groups = group(rows, views[view])
    .map(([key, list]) => ({ key, list, value: measure(list) }))
    .sort((a, b) => (b.value ?? -1) - (a.value ?? -1));
  const peak = Math.max(0, ...groups.map((g) => g.value ?? 0)) || 1;
  const name = (key: string, list: Turn[]) =>
    view === "Projects"
      ? folderName(key)
      : view === "Conversations"
        ? `${folderName(projectName(list[0]))} · ${new Date(
            list[0].ended,
          ).toLocaleString(undefined, {
            month: "short",
            day: "numeric",
            hour: "2-digit",
            minute: "2-digit",
          })}`
        : key;
  return (
    <div className="usage-breakdown">
      <div className="usage-controls">
        <b>
          All the numbers <UsageHelp topic="Breakdown" />
        </b>
        {(Object.keys(views) as View[]).map((v) => (
          <button
            key={v}
            aria-pressed={v === view}
            onClick={() => {
              setView(v);
              setAll(false);
            }}
          >
            {v}
          </button>
        ))}
      </div>
      <table>
        <thead>
          <tr>
            <th>{view.slice(0, -1)}</th>
            <th>{cost}</th>
            <th>Per request</th>
            <th>Tokens</th>
            <th>Requests</th>
            <th>Time</th>
          </tr>
        </thead>
        <tbody>
          {(all ? groups : groups.slice(0, SHOWN)).map(
            ({ key, list, value }) => {
              const total = metrics[cost](list);
              const priced = list.filter(
                (t) => metrics[cost]([t]) != null,
              ).length;
              return (
                <tr key={key}>
                  <td title={view === "Conversations" ? undefined : key}>
                    <span className="breakdown-name">{name(key, list)}</span>
                    <span
                      className="breakdown-bar"
                      style={{ width: `${(100 * (value ?? 0)) / peak}%` }}
                    >
                      <AgentBar rows={list} metric={metric} />
                    </span>
                  </td>
                  <td>
                    <b>{displayValue(total, cost)}</b>
                  </td>
                  <td>{formatUsd(total == null ? null : total / priced)}</td>
                  <td title={count(tokens(list))}>{short(tokens(list))}</td>
                  <td>{count(list.length)}</td>
                  <td>{duration(list)}</td>
                </tr>
              );
            },
          )}
        </tbody>
      </table>
      {groups.length > SHOWN && (
        <button className="view-insights" onClick={() => setAll(!all)}>
          {all ? "Show fewer" : `Show all ${count(groups.length)}`}
        </button>
      )}
    </div>
  );
}

const short = (n: number | null) =>
  n == null
    ? "—"
    : n.toLocaleString(undefined, {
        notation: "compact",
        maximumFractionDigits: 1,
      });

/** At which time of day the requests ended, over all days of the selection. */
export function Hours({ rows, metric }: { rows: Turn[]; metric: Metric }) {
  const hours = byHour(rows, metric);
  const peak = Math.max(0, ...hours.map((h) => h ?? 0)) || 1;
  return (
    <div className="usage-trend">
      <div className="usage-line chart-title">
        <b>
          Time of day <UsageHelp topic="Time of day" />
        </b>
      </div>
      <div
        className="usage-bars"
        role="group"
        aria-label={metric + " by time of day"}
      >
        {hours.map((value, hour) => (
          <div
            key={hour}
            title={`${hour}:00–${hour + 1}:00 · ${
              value == null ? "No requests" : displayValue(value, metric)
            }`}
          >
            {hour % 6 === 0 && <small>{hour}:00</small>}
            <span style={{ height: (100 * (value ?? 0)) / peak + "%" }} />
          </div>
        ))}
      </div>
    </div>
  );
}
