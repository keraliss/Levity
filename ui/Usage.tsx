import { UsageRing } from "./UsageRing";
import { UsageHelp } from "./UsageHelp";
import { Breakdown, Highlights, Hours, ValueCard } from "./UsageBreakdown";
import { UsagePrivacy } from "./UsagePrivacy";
import { labelKey } from "./useUsage";
import { Fragment, useState, useEffect } from "react";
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
  folderName,
  agentName,
  modelName,
  compact,
  count,
  exactValue,
  tokens,
  ranges,
  sum,
  duration,
  dollars,
  formatUsd,
  simulatedApiCost,
  simulatedApiValue,
  group,
  chart,
  usageCsv,
  change,
  currentWindows,
  billingOf,
  classify,
  displayValue,
  metrics,
  ranking,
  type Billing,
  type Metric,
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
      <h4>
        Plan limits across all projects <UsageHelp topic="Plan limits" />
      </h4>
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
      <h4>
        Estimated API costs this month · all projects{" "}
        <UsageHelp topic="API costs" />
      </h4>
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
              <span>{folderName(name)}</span>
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

function SessionLabels({
  rows,
  labels,
  update,
}: {
  rows: Turn[];
  labels: Record<string, Billing>;
  update: (labels: Record<string, Billing>) => void;
}) {
  const groups = group(
    rows.filter((t) => billingOf(t) === "unknown"),
    (t) => t.session,
  );
  if (!groups.length) return null;
  return (
    <details>
      <summary>
        Label sessions across dates ·{" "}
        {groups.filter(([id]) => !labels[id]).length} unknown
      </summary>
      <p>
        Labels apply to unidentified requests in the same session, including
        future requests. They never add costs.
      </p>
      {groups.map(([id, list]) => (
        <label className="usage-line" key={id}>
          <span>
            {agentName(list[0])} · {folderName(projectName(list[0]))} ·{" "}
            {new Date(list[0].ended).toLocaleString()}
          </span>
          <select
            value={labels[id] ?? "unknown"}
            onChange={(e) => {
              const next = { ...labels };
              if (e.target.value === "unknown") delete next[id];
              else next[id] = e.target.value as Billing;
              localStorage.setItem(labelKey, JSON.stringify(next));
              update(next);
            }}
          >
            <option value="unknown">Unknown</option>
            <option value="plan">Plan</option>
            <option value="api">API</option>
          </select>
        </label>
      ))}
    </details>
  );
}
function Rankings({ rows, metric }: { rows: Turn[]; metric: Metric }) {
  return (
    <div className="usage-grid insight-ranks">
      {(
        [
          ["Projects", projectName],
          ["Agents", agentName],
          ["Models", modelName],
        ] as const
      ).map(([title, key]) => {
        const ranked = ranking(rows, key, metric);
        const names = ranked.map((r) => r.name.split(/[\\/]/).pop());
        return (
          <div key={title}>
            <h4>
              {title} <UsageHelp topic={title} />
            </h4>
            <UsageRing
              title={title}
              metric={metric}
              items={ranked.map((item, i) => {
                const short = names[i];
                const label =
                  title !== "Projects"
                    ? item.name
                    : short && names.indexOf(short) === names.lastIndexOf(short)
                      ? short
                      : folderName(item.name) + " · " + (i + 1);
                return { ...item, label };
              })}
            />
          </div>
        );
      })}
    </div>
  );
}

export function Usage(data: UsageData) {
  const { rows, warning, refresh, status } = data;
  const [view, setView] = useState<"Plans" | "Insights" | "API costs">("Plans");
  const api = view === "API costs";
  const [labels, setLabels] = useState<Record<string, Billing>>(() => {
    try {
      return JSON.parse(localStorage.getItem(labelKey) ?? "{}") ?? {};
    } catch {
      return {};
    }
  });
  useEffect(() => {
    if (!data.loaded || data.error) return;
    const ids = new Set(rows.map((t) => t.session));
    const kept = Object.entries(labels).filter(([id]) => ids.has(id));
    if (kept.length === Object.keys(labels).length) return;
    const next = Object.fromEntries(kept);
    if (kept.length) localStorage.setItem(labelKey, JSON.stringify(next));
    else localStorage.removeItem(labelKey);
    setLabels(next);
  }, [data.loaded, data.error, rows, labels]);
  const classified = classify(rows, labels);
  return (
    <div className="usage">
      <div className="usage-controls usage-nav">
        {(["Plans", "Insights", "API costs"] as const).map((tab) => (
          <button
            key={tab}
            aria-pressed={tab === view}
            onClick={() => setView(tab)}
          >
            {tab}
          </button>
        ))}
        <button onClick={() => refresh({ manual: true })}>Refresh</button>
      </div>
      <UsagePrivacy {...data} />
      {api ? (
        <ApiCosts {...data} />
      ) : view === "Plans" ? (
        <>
          <Plans {...data} />
          <button className="view-insights" onClick={() => setView("Insights")}>
            Explore your activity →
          </button>
        </>
      ) : null}
      {Object.entries(status.alerts)
        .filter(
          ([key]) => view !== "Insights" && key.startsWith("budget|") === api,
        )
        .map(([key, text]) => (
          <p role="alert" key={key}>
            {text}
          </p>
        ))}
      {warning && <p role="alert">{warning}</p>}
      {view !== "Plans" && (
        <Activity
          key={view}
          data={data}
          api={api}
          rows={
            api ? classified.filter((t) => billingOf(t) === "api") : classified
          }
          labels={labels}
          update={setLabels}
        />
      )}
    </div>
  );
}

function RequestDetails({ rows }: { rows: Turn[] }) {
  return (
    <div className="request-details">
      <p>
        Session ID <code>{rows[0].session}</code>
      </p>
      {rows.map((t, i) => (
        <div className="request-record" key={i}>
          <b>{new Date(t.ended).toISOString()}</b>
          <span>
            {agentName(t)} · {t.model || "Default model"} · {count(t.ms)} ms
          </span>
          <span>Project · {projectName(t)}</span>
          {t.team && (
            <span>
              Available helpers ·{" "}
              {t.team.eligible
                .map((id) => (id === "codex-api" ? "Codex · API" : agents[id]))
                .join(", ") || "None"}{" "}
              · {t.team.calls.length} calls
            </span>
          )}
          {t.team?.calls.map((c) => (
            <span key={c.helper}>
              {c.helper === "codex-api"
                ? "Codex · API"
                : c.helper === "agy"
                  ? "Antigravity"
                  : agents[c.helper]}
              {c.model && " · Requested " + c.model} ·{" "}
              {c.success == null
                ? "Unfinished"
                : c.success
                  ? "Completed"
                  : "Failed"}{" "}
              · {count(c.promptChars)} prompt characters
              {c.elapsedMs != null && " · " + count(c.elapsedMs) + " ms"}
            </span>
          ))}
          <span>
            Billing · {billingOf(t)}
            {t.labeled ? " (your label)" : ""}
          </span>
          <span>Input · {count(t.input)} tokens</span>
          <span>Cached input · {count(t.cached)} tokens</span>
          {t.input != null && t.cached != null && t.cached <= t.input && (
            <span>Uncached input · {count(t.input - t.cached)} tokens</span>
          )}
          <span>Output · {count(t.output)} tokens</span>
          <span>
            API estimate · {t.apiEstimate == null ? "—" : "$" + t.apiEstimate}
          </span>
          {t.apiEstimate == null && simulatedApiCost(t) != null && (
            <span>Simulated API value · {formatUsd(simulatedApiCost(t))}</span>
          )}
        </div>
      ))}
    </div>
  );
}

/** The totals that are compared with the period before. */
const compared: Record<string, (rows: Turn[]) => number | null> = {
  "Reported tokens": tokens,
  Requests: metrics.Requests,
  Sessions: (rows) => group(rows, (t) => t.session).length,
  "Time on requests": metrics.Time,
  "API estimate": metrics["API cost"],
};

function Activity({
  data: { error, loaded, rows: original, prices },
  labels,
  update,
  api,
  rows,
}: {
  data: UsageData;
  labels: Record<string, Billing>;
  update: (labels: Record<string, Billing>) => void;
  api: boolean;
  rows: Turn[];
}) {
  const [exporting, setExporting] = useState(false);
  const [expanded, expand] = useState<string | null>(null);
  const [result, message] = useState("");
  const [project, setProject] = useState("");
  const [range, setRange] = useState<(typeof ranges)[number]>("7 days");
  const [source, setSource] = useState<"all" | Billing>(api ? "api" : "all");
  const [choice, choose] = useState<Metric | null>(null);
  const selected = rows.filter(
    (t) =>
      (source === "all" || billingOf(t) === source) &&
      (!project || projectName(t) === project),
  );
  const now = new Date();
  const initial = chart(selected, range, now, api ? "API cost" : "Requests");
  const { filtered, previous, before, until } = initial;
  const costs = sum(filtered, "apiEstimate") != null;
  const hasValue = !api && simulatedApiValue(filtered).total != null;
  const reported = tokens(filtered);
  const metric: Metric =
    choice &&
    (choice !== "API cost" || costs) &&
    (choice !== "API value" || hasValue) &&
    (choice !== "Tokens" || reported)
      ? choice
      : api && costs
        ? "API cost"
        : hasValue
          ? "API value"
          : "Requests";
  const measure = metrics[metric];
  const bars =
    metric === (api ? "API cost" : "Requests")
      ? initial.bars
      : chart(selected, range, now, metric).bars;
  const peak = Math.max(0, ...bars.map((b) => b.value ?? 0));
  const scale = Math.max(peak, ...bars.map((b) => b.prior ?? 0)) || 1;
  const sessions = group(filtered, (t) => t.session);
  const days = new Set(filtered.map((t) => new Date(t.ended).toDateString()))
    .size;
  const assistants = group(filtered, (t) => t.agent)
    .map(([id, turns]) => ({
      id,
      name: agentName(turns[0]),
      value: measure(turns),
    }))
    .filter((a) => a.value != null)
    .sort((a, b) => (b.value ?? 0) - (a.value ?? 0));
  async function exportRows(full: boolean) {
    setExporting(false);
    message("");
    try {
      if (
        await call<boolean>("export_usage", { csv: usageCsv(filtered, full) })
      )
        message("Exported " + filtered.length + " turns.");
    } catch (e) {
      message("Export failed. " + String(e));
    }
  }
  return (
    <section className="usage-activity">
      {api ? (
        <h4>API session history</h4>
      ) : (
        <div className="usage-controls">
          <b>
            Payment method <UsageHelp topic="Billing type" />
          </b>
          {(["all", "plan", "api", "unknown"] as const).map((key, i) => (
            <button
              key={key}
              aria-pressed={key === source}
              onClick={() => {
                setSource(key);
                choose(null);
                message("");
              }}
            >
              {["All usage", "Plan", "API", "Unknown"][i]}
            </button>
          ))}
        </div>
      )}
      {rows.length > 0 && (
        <div className="usage-controls">
          <select
            aria-label="Usage project"
            value={project}
            onChange={(e) => setProject(e.target.value)}
          >
            <option value="">All projects</option>
            {group(rows, projectName).map(([p]) => (
              <option key={p} value={p}>
                {folderName(p)}
              </option>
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
            aria-expanded={exporting}
            onClick={() => setExporting(!exporting)}
          >
            Export CSV
          </button>
        </div>
      )}
      {exporting && filtered.length > 0 && !error && (
        <div className="usage-export">
          <p>
            CSV includes usage, models, timestamps and billing. Private CSV
            replaces project paths and session IDs with numbers. Full CSV
            includes both identifiers.
          </p>
          <button onClick={() => exportRows(false)}>Save private CSV</button>
          <button onClick={() => exportRows(true)}>Save full CSV</button>
          <button onClick={() => setExporting(false)}>Cancel</button>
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
            ? "No matching usage. Try another filter or label an unknown session."
            : api
              ? "API sessions will appear here. You can label unknown sessions in Insights."
              : "Send a message to an agent in Levity. Your activity chart will appear after it replies."}
        </p>
      ) : (
        <>
          {!api && (
            <h3 className="usage-summary">
              {count(filtered.length)}{" "}
              {filtered.length === 1 ? "request" : "requests"} in{" "}
              {count(sessions.length)}{" "}
              {sessions.length === 1 ? "conversation" : "conversations"}
              <span>
                {" "}
                · {days} active {days === 1 ? "day" : "days"}
              </span>
            </h3>
          )}
          {hasValue && (
            <ValueCard rows={filtered} updatedAt={prices?.updatedAt} />
          )}
          <div className="usage-grid">
            {Object.entries({
              "Reported tokens": compact(reported),
              Requests: count(filtered.length),
              Sessions: count(sessions.length),
              "Time on requests": duration(filtered),
              ...(source === "api" || costs
                ? { "API estimate": dollars(filtered) }
                : {}),
            }).map(([label, value]) => (
              <div key={label}>
                {label} <UsageHelp topic={label} />
                <strong
                  title={
                    label === "Reported tokens" && reported != null
                      ? count(reported) + " tokens"
                      : undefined
                  }
                >
                  {value}
                </strong>
                {previous.length > 0 && compared[label] && (
                  <small title="Compared with the previous period">
                    {change(
                      compared[label](filtered),
                      compared[label](previous),
                    )}
                  </small>
                )}
              </div>
            ))}
          </div>
          <div className="usage-controls usage-measure">
            <b>
              Where it went <UsageHelp topic="Usage breakdown" />
            </b>
            {(Object.keys(metrics) as Metric[])
              .filter(
                (k) =>
                  (k !== "API cost" || costs) &&
                  (k !== "API value" || hasValue),
              )
              .map((k) => (
                <button
                  key={k}
                  disabled={k === "Tokens" && !reported}
                  aria-pressed={metric === k}
                  onClick={() => choose(k)}
                >
                  {k}
                </button>
              ))}
          </div>
          <Rankings rows={filtered} metric={metric} />
          {(metric === "Tokens" ||
            metric === "API cost" ||
            metric === "API value") && (
            <small>
              Shares use{" "}
              {metric === "Tokens"
                ? "reported tokens"
                : metric === "API value"
                  ? "estimated API values"
                  : "reported API estimates"}{" "}
              only. A dash means unavailable.
            </small>
          )}
          <h4>Highlights</h4>
          <Highlights rows={filtered} api={api} />
          <Breakdown rows={filtered} metric={metric} api={api} />
          <h4>When you used it</h4>
          <div className={range === "Today" ? "" : "usage-charts"}>
            <div className="usage-trend">
              <div className="usage-line chart-title">
                <b>
                  {metric}{" "}
                  {range === "Today"
                    ? "by hour"
                    : range === "All"
                      ? "by month"
                      : "by day"}{" "}
                  <UsageHelp topic="Usage over time" />
                </b>
                {previous.length > 0 && (
                  <span
                    title={
                      before.toLocaleDateString() +
                      " – " +
                      until.toLocaleString() +
                      " · " +
                      exactValue(measure(previous), metric)
                    }
                  >
                    {change(measure(filtered), measure(previous))} vs. previous
                    period ({displayValue(measure(previous), metric)})
                  </span>
                )}
              </div>
              <div
                className="usage-bars"
                role="group"
                aria-label={metric + " over time"}
              >
                {bars.map(({ label, value, empty, prior, items }, index) => {
                  const segments = assistants
                    .map((a) => ({
                      ...a,
                      amount:
                        measure(items.filter((t) => t.agent === a.id)) ?? 0,
                    }))
                    .filter((a) => a.amount > 0);
                  return (
                    <div
                      key={label}
                      title={
                        label +
                        " · " +
                        (empty
                          ? "No requests"
                          : exactValue(value, metric) + " " + metric) +
                        segments
                          .map(
                            (a) =>
                              " · " +
                              a.name +
                              " " +
                              exactValue(a.amount, metric),
                          )
                          .join("") +
                        (previous.length
                          ? " · previous " + exactValue(prior, metric)
                          : "")
                      }
                    >
                      {bars.length <= 7 && !empty && value != null && (
                        <b
                          style={{
                            bottom:
                              (Math.max(value, prior ?? 0) / scale) * 100 + "%",
                          }}
                        >
                          {displayValue(value, metric)}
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
                        className="usage-stack"
                        style={{ height: ((value ?? 0) / scale) * 100 + "%" }}
                      >
                        {segments.map((a) => (
                          <i
                            key={a.id}
                            style={{
                              height: (a.amount / (value || 1)) * 100 + "%",
                              background: "var(--dot-" + a.id + ")",
                            }}
                          />
                        ))}
                      </span>
                    </div>
                  );
                })}
              </div>
              <div className="usage-axis">
                {assistants.map((a) => (
                  <span key={a.id}>
                    <i style={{ background: "var(--dot-" + a.id + ")" }} />
                    {a.name}{" "}
                    <b title={exactValue(a.value, metric)}>
                      {displayValue(a.value, metric)}
                    </b>
                  </span>
                ))}
                {previous.length > 0 && (
                  <span>
                    <i />
                    Previous period
                  </span>
                )}
              </div>
            </div>
            {range !== "Today" && <Hours rows={filtered} metric={metric} />}
          </div>
          {filtered.some((t) => t.input == null && t.output == null) &&
            reported != null && (
              <p>
                Some requests have no token count, because the agent did not
                report one. Their time and request counts are included.
              </p>
            )}
          {!reported && (
            <p>
              No tokens reported for this selection. Request counts and time are
              still available.
            </p>
          )}
          <details>
            <summary>Technical details</summary>
            <h4>
              Token counts <UsageHelp topic="Token counts" />
            </h4>
            <p>
              {count(sum(filtered, "input"))} input (including{" "}
              {count(sum(filtered, "cached"))} cached) ·{" "}
              {count(sum(filtered, "output"))} output
            </p>
            <h4>Sessions</h4>
            <p>
              Select a date to see each matching request. Times are local in the
              summary and UTC in the records. A dash means no data was reported.
            </p>
            <table>
              <thead>
                <tr>
                  {[
                    "Last request",
                    "Project",
                    "Agent / model",
                    "Requests",
                    "Time",
                    "Tokens",
                    ...(source === "api" || costs ? ["API est."] : []),
                  ].map((h) => (
                    <th key={h}>{h}</th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {sessions.map(([id, list]) => (
                  <Fragment key={id}>
                    <tr>
                      <td>
                        <button
                          className="request-toggle"
                          aria-expanded={expanded === id}
                          onClick={() => expand(expanded === id ? null : id)}
                        >
                          {expanded === id ? "▾" : "▸"}{" "}
                          {new Date(list[0].ended).toLocaleString()}
                        </button>
                      </td>
                      <td>
                        {group(list, projectName)
                          .map(([p]) => folderName(p))
                          .join(", ")}
                      </td>
                      <td>
                        {group(list, (t) => agentName(t) + " / " + modelName(t))
                          .map(([m]) => m)
                          .join(", ")}
                      </td>
                      <td>{count(list.length)}</td>
                      <td>{duration(list)}</td>
                      <td>{count(tokens(list))}</td>
                      {(source === "api" || costs) && <td>{dollars(list)}</td>}
                    </tr>
                    {expanded === id && (
                      <tr>
                        <td colSpan={source === "api" || costs ? 7 : 6}>
                          <RequestDetails rows={list} />
                        </td>
                      </tr>
                    )}
                  </Fragment>
                ))}
              </tbody>
            </table>
          </details>
        </>
      )}
      {!api && loaded && !error && (
        <SessionLabels
          rows={original.filter((t) => !project || projectName(t) === project)}
          labels={labels}
          update={update}
        />
      )}
    </section>
  );
}
