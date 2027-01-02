import type { AgentUsage } from "./chatApi";
export const agents = {
  claude: "Claude",
  codex: "Codex",
  agy: "Gemini",
  local: "Local",
};
export type Billing = "plan" | "api" | "unknown";
export type Turn = {
  team?: {
    eligible: ("claude" | "codex" | "codex-api" | "agy")[];
    calls: {
      helper: "claude" | "codex" | "codex-api" | "agy";
      model?: string | null;
      promptChars: number;
      elapsedMs: number | null;
      success: boolean | null;
    }[];
  };
  billing?: Billing;
  labeled?: boolean;
  session: string;
  project: string | null;
  agent: keyof typeof agents;
  model: string;
  ended: number;
  ms: number;
  input: number | null;
  cached: number | null;
  output: number | null;
  apiEstimate: number | null;
};
export const projectName = (t: Turn) => t.project ?? "No folder";
export const agentName = (t: Turn) => agents[t.agent];
export const modelName = (t: Turn) => t.model || agentName(t) + " default";
// The same units for everyone: the system format can count in lakh and crore.
const exact = new Intl.NumberFormat("en-US");
const short = new Intl.NumberFormat("en-US", {
  notation: "compact",
  maximumSignificantDigits: 3,
});
/** Every digit, for details and titles. */
export const count = (n: number | null) => (n == null ? "—" : exact.format(n));
/** Three digits and K, M or B. Give the exact `count` as the title. */
export const compact = (n: number | null) =>
  n == null ? "—" : short.format(n);
export function sum(
  rows: Turn[],
  ...keys: ("input" | "output" | "cached" | "apiEstimate" | "ms")[]
) {
  let total: number | null = null;
  for (const t of rows)
    for (const k of keys) if (t[k] != null) total = (total ?? 0) + t[k];
  return total;
}
export const tokens = (rows: Turn[]) => sum(rows, "input", "output");
export function duration(rows: Turn[]) {
  return formatTime(sum(rows, "ms") ?? 0);
}
function formatTime(ms: number) {
  const s = Math.round(ms / 1000);
  return s >= 3600
    ? Math.floor(s / 3600) + "h " + Math.floor((s % 3600) / 60) + "m"
    : s >= 60
      ? Math.floor(s / 60) + "m " + (s % 60) + "s"
      : s + "s";
}
export function formatUsd(n: number | null) {
  return n == null
    ? "—"
    : n > 0 && n < 0.01
      ? "<$0.01"
      : "$" +
        n.toLocaleString("en-US", {
          minimumFractionDigits: 2,
          maximumFractionDigits: 2,
        });
}
export function dollars(rows: Turn[]) {
  return formatUsd(sum(rows, "apiEstimate"));
}

// Standard pay-as-you-go API rates in USD per 1M tokens.
export type ModelRate = { input: number; cached: number; output: number };
export type PriceTable = Record<string, ModelRate>;
export type PriceCache = { updatedAt: number; models: PriceTable };

let liveRates: PriceTable | null = null;
export function setLiveRates(models: PriceTable | null) {
  liveRates = models && Object.keys(models).length > 0 ? models : null;
}

function matchLiveRate(m: string, table: PriceTable): ModelRate | null {
  if (table[m]) return table[m];
  const stripped = m.replace(/-(?:low|medium|high|xhigh)$/, "");
  if (stripped !== m && table[stripped]) return table[stripped];
  const undated = stripped.replace(/-\d{8}$/, "");
  if (undated !== stripped && table[undated]) return table[undated];
  return null;
}

const rates: [RegExp, ModelRate][] = [
  [/opus-(?:3|4(?![.-][5-9]))/, { input: 15, cached: 1.5, output: 75 }],
  [/opus/, { input: 5, cached: 0.5, output: 25 }],
  [/sonnet/, { input: 3, cached: 0.3, output: 15 }],
  [/haiku/, { input: 1, cached: 0.1, output: 5 }],
  [/gpt-5(?:\.\d+)?-pro/, { input: 15, cached: 1.5, output: 120 }],
  [/gpt-5(?:\.\d+)?-nano/, { input: 0.05, cached: 0.005, output: 0.4 }],
  [
    /gpt-5(?:\.\d+)?-mini|codex-mini/,
    { input: 0.25, cached: 0.025, output: 2 },
  ],
  [/gpt-5\.4/, { input: 2.5, cached: 0.25, output: 15 }],
  [/gpt-5|codex/, { input: 1.25, cached: 0.125, output: 10 }],
  [/o[34]-mini/, { input: 1.1, cached: 0.275, output: 4.4 }],
  [/\bo3\b/, { input: 2, cached: 0.5, output: 8 }],
  [/gpt-4\.1-nano/, { input: 0.1, cached: 0.025, output: 0.4 }],
  [/gpt-4\.1-mini/, { input: 0.4, cached: 0.1, output: 1.6 }],
  [/gpt-4\.1/, { input: 2, cached: 0.5, output: 8 }],
  [/gpt-4o-mini/, { input: 0.15, cached: 0.075, output: 0.6 }],
  [/gpt-4o/, { input: 2.5, cached: 1.25, output: 10 }],
  [/flash-lite/, { input: 0.1, cached: 0.025, output: 0.4 }],
  [/flash/, { input: 0.3, cached: 0.075, output: 2.5 }],
  [/gemini/, { input: 1.25, cached: 0.3125, output: 10 }],
];
const defaultRates: Partial<Record<Turn["agent"], ModelRate>> = {
  claude: { input: 3, cached: 0.3, output: 15 },
  codex: { input: 1.25, cached: 0.125, output: 10 },
  agy: { input: 1.25, cached: 0.3125, output: 10 },
};

export function modelRate(
  t: Pick<Turn, "agent" | "model">,
  table: PriceTable | null = liveRates,
): ModelRate | null {
  if (t.agent === "local") return null;
  const m = t.model.trim().toLowerCase();
  if (!m) return defaultRates[t.agent] ?? null;
  if (table) {
    const live = matchLiveRate(m, table);
    if (live) return live;
  }
  return rates.find(([pattern]) => pattern.test(m))?.[1] ?? null;
}

export function simulatedApiCost(
  t: Turn,
  table: PriceTable | null = liveRates,
): number | null {
  if (t.apiEstimate != null) return t.apiEstimate;
  if (t.input == null && t.output == null) return null;
  const rate = modelRate(t, table);
  if (!rate) return null;
  const totalIn = t.input ?? 0;
  const cachedIn = Math.min(t.cached ?? 0, totalIn);
  const uncachedIn = Math.max(0, totalIn - cachedIn);
  const out = t.output ?? 0;
  return (
    (uncachedIn * rate.input + cachedIn * rate.cached + out * rate.output) /
    1_000_000
  );
}

export function simulatedApiValue(
  rows: Turn[],
  table: PriceTable | null = liveRates,
) {
  let total: number | null = null;
  let priced = 0;
  let planTotal: number | null = null;
  let planPriced = 0;
  let unknownTotal: number | null = null;
  let assumed = 0;
  for (const t of rows) {
    const cost = simulatedApiCost(t, table);
    if (cost == null) continue;
    total = (total ?? 0) + cost;
    priced++;
    if (t.apiEstimate == null && !t.model.trim()) assumed++;
    const billing = billingOf(t);
    if (billing === "plan") {
      planTotal = (planTotal ?? 0) + cost;
      planPriced++;
    } else if (billing === "unknown") unknownTotal = (unknownTotal ?? 0) + cost;
  }
  return {
    total,
    priced,
    planTotal,
    planPriced,
    unknownTotal,
    /** Requests without a model name, priced at a typical rate of their agent. */
    assumed,
  };
}
/** What reading cached input again at the full input price would have added. */
export function cacheSavings(rows: Turn[]) {
  let saved = 0;
  for (const t of rows) {
    const rate = modelRate(t);
    if (rate)
      saved +=
        (Math.min(t.cached ?? 0, t.input ?? 0) * (rate.input - rate.cached)) /
        1_000_000;
  }
  return saved;
}
export function group(rows: Turn[], key: (t: Turn) => string) {
  const groups = new Map<string, Turn[]>();
  for (const row of rows) {
    const k = key(row);
    if (!groups.has(k)) groups.set(k, []);
    groups.get(k)!.push(row);
  }
  return [...groups];
}
export const billingOf = (t: Turn): Billing =>
  t.apiEstimate != null ? "api" : (t.billing ?? "unknown");
export function classify(rows: Turn[], labels: Record<string, Billing>) {
  return rows.map((t) =>
    billingOf(t) === "unknown" && labels[t.session]
      ? { ...t, billing: labels[t.session], labeled: true }
      : t,
  );
}

export const metrics = {
  Tokens: tokens,
  Requests: (rows: Turn[]) => rows.length,
  Time: (rows: Turn[]) => sum(rows, "ms"),
  "API value": (rows: Turn[]) => simulatedApiValue(rows).total,
  "API cost": (rows: Turn[]) => sum(rows, "apiEstimate"),
};
export type Metric = keyof typeof metrics;
/** The name inside a sentence. */
export const metricName = (metric: Metric) =>
  metric.startsWith("API") ? metric : metric.toLowerCase();
export function ranking(
  rows: Turn[],
  key: (t: Turn) => string,
  metric: Metric,
) {
  const measure = metrics[metric];
  const total = measure(rows);
  return group(rows, key)
    .map(([name, list]) => {
      const value = measure(list);
      return {
        name,
        value,
        share: total && value != null ? (100 * value) / total : null,
      };
    })
    .sort((a, b) => (b.value ?? -1) - (a.value ?? -1));
}
/** The value on screen; `exactValue` is for its title. */
export const displayValue = (n: number | null, metric: Metric) =>
  metric === "Tokens" ? compact(n) : exactValue(n, metric);
export function exactValue(n: number | null, metric: Metric) {
  if (n == null) return "—";
  if (metric === "Time") return formatTime(n);
  return metric === "API cost" || metric === "API value"
    ? formatUsd(n)
    : count(n);
}
/** Each hour of the day over all days, or null when nothing happened in it. */
export function byHour(rows: Turn[], metric: Metric) {
  const hours: Turn[][] = Array.from({ length: 24 }, () => []);
  for (const t of rows) hours[new Date(t.ended).getHours()].push(t);
  return hours.map((list) => (list.length ? metrics[metric](list) : null));
}

export type Highlight = { label: string; value: string; note: string };
/** Facts worth knowing about `rows`, leaving out those that the data cannot answer. */
export function highlights(
  rows: Turn[],
  cost: "API value" | "API cost",
): Highlight[] {
  if (!rows.length) return [];
  const measure = metrics[cost];
  const requests = (n: number) =>
    `${count(n)} ${n === 1 ? "request" : "requests"}`;
  const withCost = (list: Turn[]) => {
    const total = measure(list);
    return (
      requests(list.length) + (total == null ? "" : ` · ${formatUsd(total)}`)
    );
  };
  const found: Highlight[] = [];

  const days = group(rows, (t) => new Date(t.ended).toDateString()).sort(
    (a, b) => b[1].length - a[1].length,
  );
  if (days.length > 1)
    found.push({
      label: "Busiest day",
      value: new Date(days[0][1][0].ended).toLocaleDateString(undefined, {
        weekday: "short",
        month: "short",
        day: "numeric",
      }),
      note: withCost(days[0][1]),
    });

  const sessions = group(rows, (t) => t.session)
    .map(([, list]) => ({ list, total: measure(list) }))
    .sort((a, b) => (b.total ?? -1) - (a.total ?? -1));
  const top = sessions[0];
  if (sessions.length > 1 && top.total)
    found.push({
      label: "Biggest conversation",
      value: formatUsd(top.total),
      note: [
        folderName(projectName(top.list[0])),
        agentName(top.list[0]),
        requests(top.list.length),
      ].join(" · "),
    });

  const total = measure(rows);
  if (total != null) {
    const priced = rows.filter((t) => measure([t]) != null).length;
    found.push({
      label: "Average request",
      value: formatUsd(total / priced),
      note: formatTime((sum(rows, "ms") ?? 0) / rows.length) + " each",
    });
  }

  const saved = cost === "API value" ? cacheSavings(rows) : 0;
  const read = sum(rows, "input");
  if (saved >= 0.01 && read)
    found.push({
      label: "Saved by reusing input",
      value: formatUsd(saved),
      note:
        Math.round((100 * (sum(rows, "cached") ?? 0)) / read) +
        "% of input came from cache",
    });

  const calls = rows.flatMap((t) => t.team?.calls ?? []);
  if (calls.length)
    found.push({
      label: "Team helpers",
      value: count(calls.length) + " asked",
      note: count(calls.filter((c) => c.success).length) + " answered",
    });
  return found;
}
export const ranges = ["Today", "7 days", "30 days", "All"] as const;
export function chart(
  rows: Turn[],
  range: (typeof ranges)[number],
  now = new Date(),
  metric: Metric = "Tokens",
) {
  const measure = metrics[metric];
  const hourly = range === "Today",
    monthly = range === "All";
  const start = new Date(now);
  start.setHours(0, 0, 0, 0);
  if (monthly) {
    start.setDate(1);
    const first = new Date(rows.at(-1)?.ended ?? now.getTime());
    start.setFullYear(first.getFullYear(), first.getMonth());
  } else
    start.setDate(
      start.getDate() - (range === "7 days" ? 6 : range === "30 days" ? 29 : 0),
    );
  const filtered = rows.filter((t) => t.ended >= +start && t.ended <= +now);
  // Compare the same elapsed part of each period in local calendar time.
  const days = hourly ? 1 : range === "7 days" ? 7 : 30;
  function shift(date: Date, delta: number) {
    const d = new Date(date);
    d.setDate(d.getDate() + delta);
    return d;
  }
  const before = shift(start, -days),
    until = shift(now, -days);
  const previous = monthly
    ? []
    : rows.filter((t) => t.ended >= +before && t.ended <= +until);
  const buckets = new Map<number, Turn[]>();
  const key = (d: Date) =>
    hourly
      ? d.getHours()
      : monthly
        ? d.getFullYear() * 12 + d.getMonth()
        : d.getMonth() * 32 + d.getDate();
  const labels = new Map<number, string>();
  for (
    const d = new Date(start);
    d <= now;
    monthly ? d.setMonth(d.getMonth() + 1) : d.setDate(d.getDate() + 1)
  ) {
    for (let h = 0; h < (hourly ? 24 : 1); h++) {
      const k = hourly ? h : key(d);
      buckets.set(k, []);
      labels.set(
        k,
        hourly
          ? h + ":00"
          : d.toLocaleDateString(
              undefined,
              monthly
                ? { month: "short", year: "numeric" }
                : { month: "short", day: "numeric" },
            ),
      );
    }
  }
  for (const t of filtered) buckets.get(key(new Date(t.ended)))?.push(t);
  const baseline = new Map<number, Turn[]>();
  for (const t of previous) {
    const k = key(shift(new Date(t.ended), days));
    if (!baseline.has(k)) baseline.set(k, []);
    baseline.get(k)!.push(t);
  }
  return {
    filtered,
    previous,
    before,
    until,
    bars: [...buckets].map(([k, items]) => ({
      label: labels.get(k),
      items,
      value: measure(items),
      prior: measure(baseline.get(k) ?? []),
      empty: !items.length,
    })),
  };
}

export function change(current: number | null, prior: number | null) {
  if (current == null || prior == null) return "—";
  if (prior === 0) return current === 0 ? "Unchanged" : "From zero";
  const delta = (current - prior) / prior;
  return delta === 0
    ? "Unchanged"
    : (delta > 0 ? "↑ " : "↓ ") +
        Math.abs(delta * 100).toLocaleString("en-US", {
          maximumFractionDigits: 1,
        }) +
        "%";
}

export const folderName = (path: string) =>
  path.split(/[\/]/).filter(Boolean).at(-1) ?? "Root";
export function usageCsv(rows: Turn[], full = false) {
  const sessions = new Map<string, number>();
  const projects = new Map<string, number>();
  function alias(map: Map<string, number>, key: string) {
    if (!map.has(key)) map.set(key, map.size + 1);
    return map.get(key);
  }
  function cell(value: string | number | null) {
    if (value == null) return "";
    if (typeof value === "number") return String(value);
    // Keep user-controlled names literal when opened in a spreadsheet.
    const safe = /^[\s\u0000-\u001f]*[=+@-]|^[\t\r\n]/.test(value)
      ? "'" + value
      : value;
    return '"' + safe.replaceAll('"', '""') + '"';
  }
  return (
    [
      "ended_utc,session,project,agent,billing,user_labeled,model,duration_ms,input_tokens,cached_input_tokens,output_tokens,estimated_api_usd",
      ...rows.map((t) =>
        [
          new Date(t.ended).toISOString(),
          full ? t.session : "Session " + alias(sessions, t.session),
          full || !t.project
            ? t.project
            : "Project " + alias(projects, t.project),
          agentName(t),
          billingOf(t),
          t.labeled ? "yes" : "no",
          t.model,
          t.ms,
          t.input,
          t.cached,
          t.output,
          t.apiEstimate,
        ]
          .map(cell)
          .join(","),
      ),
    ].join("\r\n") + "\r\n"
  );
}

export type Limits = { menu: boolean; quota: number; budget: number };
export type Quotas = Record<string, AgentUsage | null>;
export const providers = ["claude", "codex", "agy"] as const;
export function currentWindows(
  q: AgentUsage | null | undefined,
  now = new Date(),
) {
  if (!q) return [];
  return q.windows.filter((w) => {
    const reset = w.resetsAt?.startsWith("epoch:")
      ? Number(w.resetsAt.slice(6)) * 1000
      : Date.parse(w.resetsAt ?? "");
    return (
      Number.isFinite(w.usedPercent) &&
      (Number.isFinite(reset) ? reset > +now : +now - q.updatedAt < 3600000)
    );
  });
}

// Keep an active warning through a temporary outage. Re-arm when usage recovers.
export function alertTransition(
  previous: string[],
  alerts: Record<string, string>,
  unknown: string[],
) {
  const active = Object.keys(alerts);
  return {
    fresh: active.filter((k) => !previous.includes(k)).map((k) => alerts[k]),
    next: [
      ...active,
      ...previous.filter(
        (k) => unknown.includes(k.split("|")[0]) && !active.includes(k),
      ),
    ],
  };
}

export function summary(
  rows: Turn[],
  quotas: Quotas,
  limits: Limits,
  now = new Date(),
) {
  const start = new Date(now.getFullYear(), now.getMonth(), 1);
  const month = rows.filter((t) => t.ended >= +start && t.ended <= +now);
  const today = new Date(now).setHours(0, 0, 0, 0);
  const used = tokens(month.filter((t) => t.ended >= today));
  const spend = sum(month, "apiEstimate");
  const alerts: Record<string, string> = {};
  const unknown: string[] = [];
  const lines = ["Today · " + compact(used) + " reported tokens"];
  let lowest: number | null = null;
  for (const a of providers) {
    const q = quotas[a];
    const windows = currentWindows(q, now);
    const w = windows.sort((x, y) => y.usedPercent - x.usedPercent)[0];
    if (!w) {
      if (limits.quota > 0) unknown.push(a);
      lines.push(agents[a] + " · quota unavailable");
      continue;
    }
    const left = Math.max(0, 100 - w.usedPercent);
    lowest = Math.min(lowest ?? 100, left);
    const line = agents[a] + " · " + left.toFixed(1) + "% left · " + w.label;
    lines.push(line);
    if (limits.quota > 0 && left <= limits.quota)
      alerts[[a, w.label, w.resetsAt ?? "", limits.quota].join("|")] = line;
  }
  const budget =
    "Monthly API estimate · " +
    dollars(month) +
    (limits.budget ? " of $" + limits.budget.toFixed(2) : "");
  if (limits.budget || spend != null) lines.push(budget);
  const ratio =
    limits.budget > 0 && spend != null ? spend / limits.budget : null;
  if (ratio != null && ratio >= 0.8) {
    const level = ratio >= 1 ? 100 : 80;
    alerts["budget|" + +start + "|" + limits.budget + "|" + level] =
      level + "% budget reached · " + budget;
  }
  const warning = Object.keys(alerts).length > 0;
  return {
    alerts,
    unknown,
    lines,
    ratio,
    budget,
    title:
      (warning ? "⚠ " : "") +
      "AI " +
      (lowest == null ? "—" : Math.floor(lowest) + "%"),
  };
}
