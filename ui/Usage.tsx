import { useState } from "react";
import type { useUsage } from "./useUsage";
import { isMac } from "./keys";
import { formatResetTime } from "./chat/ComposerMenu";
import { call } from "./ipc";
import "./usage.css";

import {
  agents,
  providers,
  type Turn,
  projectName,
  agentName,
  modelName,
  count,
  tokens,
  ranges,
  sum,
  duration,
  dollars,
  group,
  chart,
  usageCsv,
  change,
  currentWindows,
} from "./usageMetrics";
type UsageData = ReturnType<typeof useUsage>;

function Plans({ quota, limits, save }: UsageData) {
  const cards = providers
    .map((agent) => ({
      agent,
      q: quota[agent],
      windows: currentWindows(quota[agent]),
    }))
    .sort((a, b) => Number(!!b.windows.length) - Number(!!a.windows.length));
  return (
    <>
      <h4>Plan limits across all projects</h4>
      <div
        className={
          "usage-grid plan-cards" +
          (cards.filter((c) => c.windows.length).length === 1
            ? " one-plan"
            : "")
        }
      >
        {cards.map(({ agent, q, windows }) => (
          <div key={agent}>
            <h4>
              <i style={{ background: "var(--dot-" + agent + ")" }} />
              {agents[agent]} {q?.plan && <small>{q.plan}</small>}
              {q && windows.length > 0 && (
                <time title={new Date(q.updatedAt).toLocaleString()}>
                  As of{" "}
                  {new Date(q.updatedAt).toLocaleTimeString(undefined, {
                    hour: "numeric",
                    minute: "2-digit",
                  })}
                </time>
              )}
            </h4>
            {windows.length ? (
              windows.map((w, i) => {
                const left = Math.max(0, Math.min(100, 100 - w.usedPercent));
                const label = w.label
                  .replace(/^5h\b/, "5-hour limit")
                  .replace(/^7d\b/, "Weekly limit");
                return (
                  <div className="plan-limit" key={i}>
                    <div className="usage-line">
                      <span>{label}</span>
                      <b>{+left.toFixed(1)}% left</b>
                    </div>
                    <div
                      className="plan-track"
                      role="meter"
                      aria-label={agents[agent] + " " + label + " remaining"}
                      aria-valuenow={left}
                      aria-valuemin={0}
                      aria-valuemax={100}
                    >
                      <div
                        style={{
                          width: left + "%",
                          background:
                            left <= 10
                              ? "var(--err)"
                              : left <= 25
                                ? "var(--warn)"
                                : "var(--ok)",
                        }}
                      />
                    </div>
                    {w.resetsAt && (
                      <small>Resets {formatResetTime(w.resetsAt)}</small>
                    )}
                  </div>
                );
              })
            ) : (
              <p>
                {q === undefined
                  ? "Checking plan…"
                  : agent === "claude"
                    ? "Send a message to Claude to check your limits."
                    : agent === "agy" &&
                        /accounts\.google\.com|sign in/i.test(q?.note ?? "")
                      ? "Sign in to Antigravity, then refresh."
                      : agent === "agy" && q?.note === "agy CLI not found"
                        ? "Install Antigravity to check Gemini limits."
                        : "Limits unavailable. Try refreshing later."}
              </p>
            )}
          </div>
        ))}
      </div>
      <details className="plan-options">
        <summary>Low quota alerts{isMac ? " & menu bar" : ""}</summary>
        <form
          className="usage-controls"
          onSubmit={(e) => {
            e.preventDefault();
            const data = new FormData(e.currentTarget);
            save({
              ...limits,
              quota: Number(data.get("quota")),
              menu: data.has("menu"),
            });
            e.currentTarget.closest("details")?.removeAttribute("open");
          }}
        >
          <label>
            Notify me when{" "}
            <input
              type="number"
              name="quota"
              min="0"
              max="100"
              placeholder="Off"
              defaultValue={limits.quota || ""}
            />{" "}
            % remains
          </label>
          {isMac && (
            <label>
              <input type="checkbox" name="menu" defaultChecked={limits.menu} />{" "}
              Show lowest remaining quota in menu bar
            </label>
          )}
          <button>Save alerts</button>
        </form>
      </details>
    </>
  );
}

function ApiCosts({ status, limits, save, rows, error, loaded }: UsageData) {
  const month = new Date();
  month.setDate(1);
  month.setHours(0, 0, 0, 0);
  const billed = rows.filter(
    (t) => t.apiEstimate != null && t.ended >= +month && t.ended <= Date.now(),
  );
  return (
    <>
      <h4>Estimated API costs this month · all projects</h4>
      {!loaded || error ? null : (
        <div className="api-total">
          <b>{billed.length ? dollars(billed) : "No API costs reported"}</b>
          {status.ratio != null && (
            <>
              <span> of ${limits.budget.toFixed(2)} budget</span>
              <progress
                aria-label="Monthly API budget used"
                max={1}
                value={status.ratio}
              />
            </>
          )}
          <p>
            Only Claude sessions with an explicit API key and a reported
            estimate count here. Subscription usage is excluded.
          </p>
          {group(billed, projectName).map(([name, list]) => (
            <div key={name} className="usage-line">
              <span>{name}</span>
              {dollars(list)}
            </div>
          ))}
        </div>
      )}
      <form
        className="usage-controls"
        onSubmit={(e) => {
          e.preventDefault();
          save({
            ...limits,
            budget: Number(new FormData(e.currentTarget).get("budget")),
          });
        }}
      >
        <label>
          Monthly API budget ($){" "}
          <input
            type="number"
            name="budget"
            min="0"
            step="0.01"
            placeholder="Off"
            defaultValue={limits.budget || ""}
          />
        </label>
        <span>Alerts at 80% and 100% · Leave blank to turn off</span>
        <button>Save budget</button>
      </form>
    </>
  );
}

export function Usage(data: UsageData) {
  const { rows, warning, refresh, status } = data;
  const [api, setApi] = useState(false);
  return (
    <div className="usage">
      <div className="usage-controls usage-nav">
        <button aria-pressed={!api} onClick={() => setApi(false)}>
          Plans
        </button>
        <button aria-pressed={api} onClick={() => setApi(true)}>
          API costs
        </button>
        <button onClick={() => refresh({ manual: true })}>Refresh</button>
      </div>
      {api ? <ApiCosts {...data} /> : <Plans {...data} />}
      {Object.entries(status.alerts)
        .filter(([key]) => key.startsWith("budget|") === api)
        .map(([key, text]) => (
          <p role="alert" key={key}>
            {text}
          </p>
        ))}
      {warning && <p role="alert">{warning}</p>}
      <Activity
        key={String(api)}
        data={data}
        api={api}
        rows={api ? rows.filter((t) => t.apiEstimate != null) : rows}
      />
    </div>
  );
}

function Activity({
  data: { error, loaded },
  api,
  rows,
}: {
  data: UsageData;
  api: boolean;
  rows: Turn[];
}) {
  const [result, message] = useState("");
  const [project, setProject] = useState("");
  const [range, setRange] = useState<(typeof ranges)[number]>("7 days");
  const { filtered, bars, previous, before, until } = chart(
    rows.filter((t) => !project || projectName(t) === project),
    range,
  );
  const peak = Math.max(0, ...bars.map((b) => b.value ?? 0));
  const scale = Math.max(peak, ...bars.map((b) => b.prior ?? 0), 1);
  const sessions = group(filtered, (t) => t.session);
  async function exportRows() {
    message("");
    try {
      if (await call<boolean>("export_usage", { csv: usageCsv(filtered) }))
        message("Exported " + filtered.length + " turns.");
    } catch (e) {
      message("Export failed. " + String(e));
    }
  }
  return (
    <section className="usage-activity">
      <h4>
        {api ? "API session history" : "Activity in Levity · all sessions"}
      </h4>
      {rows.length > 0 && (
        <div className="usage-controls">
          <select
            aria-label="Usage project"
            value={project}
            onChange={(e) => setProject(e.target.value)}
          >
            <option value="">All projects</option>
            {group(rows, projectName).map(([p]) => (
              <option key={p}>{p}</option>
            ))}
          </select>
          {ranges.map((r) => (
            <button
              key={r}
              aria-pressed={range === r}
              onClick={() => setRange(r)}
            >
              {r}
            </button>
          ))}

          <button
            disabled={!!error || !filtered.length}
            title="Includes project paths and session IDs"
            onClick={exportRows}
          >
            Export CSV
          </button>
        </div>
      )}
      {result && <p role="status">{result}</p>}
      {error ? (
        <p role="alert">Could not read usage history. {error}</p>
      ) : !loaded ? (
        <p>Loading history…</p>
      ) : !filtered.length ? (
        <p>
          {rows.length
            ? "No activity for these dates and project."
            : api
              ? "Sessions with reported API costs will appear here."
              : "Send a message to an agent in Levity. Your activity chart will appear after it replies."}
        </p>
      ) : (
        <>
          <div className="usage-grid">
            {Object.entries({
              "Reported tokens": count(tokens(filtered)),
              Sessions: sessions.length,
              "Time on requests": duration(filtered),
              ...(api ? { "API estimate": dollars(filtered) } : {}),
            }).map(([label, value]) => (
              <div key={label}>
                {label}
                <strong>{value}</strong>
              </div>
            ))}
          </div>
          <div className="usage-line chart-title">
            <b>
              Tokens{" "}
              {range === "Today"
                ? "by hour"
                : range === "All"
                  ? "by month"
                  : "by day"}
            </b>
            {previous.length > 0 && (
              <span
                title={
                  before.toLocaleDateString() + " – " + until.toLocaleString()
                }
              >
                {change(tokens(filtered), tokens(previous))} vs. previous period
                ({count(tokens(previous))} tokens)
              </span>
            )}
          </div>
          <div
            className="usage-bars"
            role="group"
            aria-label="Reported tokens over time"
          >
            {bars.map(({ label, value, empty, prior }, index) => (
              <div
                key={label}
                title={
                  label +
                  " · " +
                  (empty ? "No turns" : count(value) + " tokens") +
                  (previous.length ? " · previous " + count(prior) : "")
                }
              >
                {bars.length <= 7 && value != null && (
                  <b
                    style={{
                      bottom: (Math.max(value, prior ?? 0) / scale) * 100 + "%",
                    }}
                  >
                    {value.toLocaleString(undefined, {
                      notation: "compact",
                      maximumFractionDigits: 1,
                    })}
                  </b>
                )}
                {(bars.length <= 7 ||
                  index % Math.ceil(bars.length / 6) === 0) && (
                  <small>{label}</small>
                )}
                {previous.length > 0 && (
                  <span
                    className="usage-prior"
                    style={{ height: ((prior ?? 0) / scale) * 100 + "%" }}
                  />
                )}
                <span
                  style={{
                    height: ((value ?? 0) / scale) * 100 + "%",
                  }}
                />
              </div>
            ))}
          </div>
          <div className="usage-axis">
            <span>
              Peak · {count(tokens(filtered) == null ? null : peak)} tokens
            </span>
            {previous.length > 0 && (
              <span>Grey bars show the previous period</span>
            )}
          </div>
          <details>
            <summary>Token breakdown &amp; sessions</summary>
            <p>
              {count(sum(filtered, "input"))} input (including{" "}
              {count(sum(filtered, "cached"))} cached) ·{" "}
              {count(sum(filtered, "output"))} output
            </p>
            <div className="usage-grid">
              {(
                [
                  ["Agent", agentName],
                  ["Model", modelName],
                  ["Project", projectName],
                ] as const
              ).map(([title, key]) => (
                <div key={title}>
                  <h4>{title} · tokens</h4>
                  {group(filtered, key)
                    .sort((a, b) => (tokens(b[1]) ?? -1) - (tokens(a[1]) ?? -1))
                    .map(([name, list]) => (
                      <div className="usage-line" key={name}>
                        <span title={name}>{name}</span>
                        {count(tokens(list))}
                      </div>
                    ))}
                </div>
              ))}
            </div>
            <h4>Sessions · time includes approval waits</h4>
            <table>
              <thead>
                <tr>
                  {[
                    "Last turn",
                    "Project",
                    "Agent / model",
                    "Turns",
                    "Time",
                    "Tokens",
                    ...(api ? ["API est."] : []),
                  ].map((h) => (
                    <th key={h}>{h}</th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {sessions.map(([id, list]) => (
                  <tr key={id}>
                    <td title={id}>
                      {new Date(list[0].ended).toLocaleString()}
                    </td>
                    <td>
                      {group(list, projectName)
                        .map(([p]) => p)
                        .join(", ")}
                    </td>
                    <td>
                      {group(list, (t) => agentName(t) + " / " + modelName(t))
                        .map(([m]) => m)
                        .join(", ")}
                    </td>
                    <td>{list.length}</td>
                    <td>{duration(list)}</td>
                    <td>{count(tokens(list))}</td>
                    {api && <td>{dollars(list)}</td>}
                  </tr>
                ))}
              </tbody>
            </table>
          </details>
        </>
      )}
    </section>
  );
}
