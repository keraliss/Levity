import { expect, test } from "@playwright/test";
import {
  alertTransition,
  ranking,
  billingOf,
  classify,
  projectName,
  chart,
  change,
  compact,
  count,
  displayValue,
  exactValue,
  formatUsd,
  modelRate,
  simulatedApiCost,
  simulatedApiValue,
  summary,
  usageCsv,
  type Turn,
  byHour,
  cacheSavings,
  highlights,
} from "../../ui/usageMetrics";

const now = new Date(2026, 2, 1, 12);
const turn: Turn = {
  agent: "claude",
  session: "abc",
  project: "/a",
  model: "haiku",
  ended: +now,
  ms: 1000,
  input: 150,
  cached: 100,
  output: 50,
  apiEstimate: null,
};
const limits = { menu: true, quota: 20, budget: 10 };

test("token numbers are short on screen, exact in titles and a dash without data", () => {
  expect(
    [950, 18_840, 1_634_292, 163_342_922, 1_200_000_000].map(compact),
  ).toEqual(["950", "18.8K", "1.63M", "163M", "1.2B"]);
  expect(count(163_342_922)).toBe("163,342,922");
  expect(displayValue(163_342_922, "Tokens")).toBe("163M");
  expect(exactValue(163_342_922, "Tokens")).toBe("163,342,922");
  expect(displayValue(1234, "Requests")).toBe("1,234");
  expect([compact(null), count(null), exactValue(null, "Tokens")]).toEqual([
    "—",
    "—",
    "—",
  ]);
});

test("trends align local periods and exclude the remainder of yesterday", () => {
  const earlier = { ...turn, ended: +new Date(2026, 1, 28, 12), input: 50 };
  const rows = [turn, { ...earlier, ended: earlier.ended + 1 }, earlier];
  const { bars, previous } = chart(rows, "Today", now);
  expect(previous).toEqual([earlier]);
  expect(bars[12]).toMatchObject({ value: 200, prior: 100 });
  expect(change(200, 100)).toBe("↑ 100%");
  expect(change(200, null)).toBe("—");
  expect(chart(rows, "All", now).previous).toEqual([]);
  for (const days of [7, 30] as const) {
    const prior = new Date(now);
    prior.setDate(now.getDate() - days);
    const data = chart(
      [turn, { ...earlier, ended: +prior }],
      days === 7 ? "7 days" : "30 days",
      now,
    );
    expect(data.bars).toHaveLength(days);
    expect(data.bars.at(-1)).toMatchObject({ prior: 100, value: 200 });
  }
});

test("only this month's reported API costs contribute to budget warnings", () => {
  const old = { ...turn, ended: +new Date(2026, 1, 28), apiEstimate: 50 };
  const check = (apiEstimate: number | null) =>
    summary([old, turn, { ...turn, apiEstimate }], {}, limits, now);
  expect(check(null).ratio).toBeNull();
  expect(check(7.99).alerts).toEqual({});
  expect(Object.values(check(8).alerts)[0]).toContain("80%");
  expect(Object.values(check(11).alerts)[0]).toContain("100%");
  expect(check(11).ratio).toBe(1.1);
  expect(
    summary([{ ...turn, apiEstimate: 11 }], {}, { ...limits, budget: 0 }, now)
      .alerts,
  ).toEqual({});
});

test("menu reports the tightest current window and skips expired quotas", () => {
  const q = {
    agent: "codex",
    updatedAt: +now,
    windows: [
      {
        label: "weekly",
        usedPercent: 99,
        resetsAt: "epoch:" + (+now / 1000 - 1),
      },
      { label: "daily", usedPercent: 80 },
      { label: "other", usedPercent: 25 },
    ],
  };
  const status = summary([turn], { codex: q }, limits, now);
  expect(status.title).toBe("⚠ AI 20%");
  expect(Object.values(status.alerts)).toEqual(["Codex · 20.0% left · daily"]);
  expect(
    summary([], { codex: { ...q, updatedAt: +now - 3600001 } }, limits, now)
      .title,
  ).toBe("AI —");
  expect(
    summary([], { codex: q }, { ...limits, quota: 0 }, now).alerts,
  ).toEqual({});
});

test("CSV preserves unavailable costs and protects spreadsheet cells", () => {
  const csv = usageCsv(
    [
      { ...turn, project: '/foo,"x"', model: " =1+1" },
      { ...turn, apiEstimate: 0 },
    ],
    true,
  );
  expect(csv).toContain('"/foo,""x"""');
  expect(csv).toContain('"\' =1+1",1000,150,100,50,\r\n');
  expect(csv).toContain("1000,150,100,50,0\r\n");
});

test("warnings fire once until recovery or a new budget milestone", () => {
  const alerts = { "codex|daily": "Low", "budget|80": "80%" };
  const first = alertTransition([], alerts, []);
  expect(first.fresh).toEqual(["Low", "80%"]);
  const offline = alertTransition(first.next, { "budget|80": "80%" }, [
    "codex",
  ]);
  expect(alertTransition(offline.next, alerts, []).fresh).toEqual([]);
  expect(
    alertTransition(first.next, { "budget|100": "100%" }, []).fresh,
  ).toEqual(["100%"]);
  const recovered = alertTransition(first.next, {}, []);
  expect(alertTransition(recovered.next, alerts, []).fresh).toEqual(
    first.fresh,
  );
});

test("session labels fill gaps without overriding evidence or assigning prices", () => {
  const rows: Turn[] = [
    turn,
    { ...turn, billing: "api" },
    { ...turn, apiEstimate: 0 },
    { ...turn, billing: "plan" },
  ];
  expect(rows.map(billingOf)).toEqual(["unknown", "api", "api", "plan"]);
  expect(classify(rows, { abc: "plan" }).map(billingOf)).toEqual([
    "plan",
    "api",
    "api",
    "plan",
  ]);
  const api = classify(rows, { abc: "api" });
  expect(api.map(billingOf)).toEqual(["api", "api", "api", "plan"]);
  expect(api[0].apiEstimate).toBeNull();
  expect(usageCsv(api)).toContain('"Claude","api","yes"');
  expect(usageCsv(api)).toContain('"Claude","api","no"');
});
test("rank projects by reported values, excluding missing prices from shares", () => {
  const rows = [
    turn,
    { ...turn, project: "/b", input: 550, apiEstimate: 0.6 },
    { ...turn, project: "/c", input: null, output: null, apiEstimate: 0.2 },
  ];
  expect(ranking(rows, projectName, "Tokens")).toEqual([
    { name: "/b", value: 600, share: 75 },
    { name: "/a", value: 200, share: 25 },
    { name: "/c", value: null, share: null },
  ]);
  const costs = ranking(rows, projectName, "API cost");
  expect(costs[0].share).toBeCloseTo(75);
  expect(costs.at(-1)?.value).toBeNull();
  expect(chart(rows, "Today", now, "Requests").bars[12].value).toBe(3);
  expect(chart(rows, "Today", now, "Time").bars[12].value).toBe(3000);
});

test("private exports use consistent aliases instead of paths and session IDs", () => {
  const row = {
    ...turn,
    session: "private-id",
    project: "/home/private/project",
  };
  const csv = usageCsv([row, row]);
  expect(csv).not.toContain("private");
  expect(csv.match(/"Session 1","Project 1"/g)).toHaveLength(2);
  expect(usageCsv([row], true)).toContain(
    '"private-id","/home/private/project"',
  );
});

test("simulated API value prices subscription tokens without affecting billing or budgets", () => {
  const planClaude: Turn = {
    ...turn,
    billing: "plan",
    model: "claude-sonnet-4-5",
    input: 1_000_000,
    cached: 500_000,
    output: 100_000,
    apiEstimate: null,
  };
  // 500k uncached * $3/1M ($1.50) + 500k cached * $0.30/1M ($0.15) + 100k out * $15/1M ($1.50) = $3.15
  expect(simulatedApiCost(planClaude)).toBeCloseTo(3.15, 6);

  const planCodex: Turn = {
    ...turn,
    agent: "codex",
    billing: "plan",
    model: "gpt-5.4",
    input: 200_000,
    cached: 0,
    output: 100_000,
    apiEstimate: null,
  };
  // 200k * $2.50/1M ($0.50) + 100k * $15/1M ($1.50) = $2.00
  expect(simulatedApiCost(planCodex)).toBeCloseTo(2.0, 6);

  const reportedApi: Turn = {
    ...turn,
    billing: "api",
    apiEstimate: 1.25,
  };
  expect(simulatedApiCost(reportedApi)).toBe(1.25);

  const localTurn: Turn = { ...turn, agent: "local", model: "qwen" };
  expect(modelRate(localTurn)).toBeNull();
  expect(simulatedApiCost(localTurn)).toBeNull();

  const noTokens: Turn = { ...turn, input: null, cached: null, output: null };
  expect(simulatedApiCost(noTokens)).toBeNull();

  const val = simulatedApiValue([
    planClaude,
    planCodex,
    reportedApi,
    localTurn,
    noTokens,
  ]);
  expect(val.priced).toBe(3);
  expect(val.planPriced).toBe(2);
  expect(val.total).toBeCloseTo(6.4, 6);
  expect(val.planTotal).toBeCloseTo(5.15, 6);
  expect(displayValue(val.total, "API value")).toBe("$6.40");
  expect(formatUsd(0.001)).toBe("<$0.01");

  // Budget warnings remain strictly based on reported apiEstimate.
  expect(summary([planClaude, planCodex], {}, limits, now).ratio).toBeNull();

  // Live rates override built-in rates, including reasoning/date suffixes.
  const live = {
    "claude-sonnet-4-5": { input: 6, cached: 0.6, output: 30 },
  };
  expect(
    simulatedApiCost({ ...planClaude, model: "claude-sonnet-4-5-high" }, live),
  ).toBeCloseTo(6.3, 6);
  expect(
    simulatedApiCost(
      { ...planClaude, model: "claude-sonnet-4-5-20251001" },
      live,
    ),
  ).toBeCloseTo(6.3, 6);
});

test("highlights name the busiest day, the costliest chat and what caching saved", () => {
  const at = (day: number, hour: number) => +new Date(2026, 0, day, hour, 30);
  const row = (extra: Partial<Turn>): Turn => ({
    session: "a",
    project: "/work/app",
    agent: "claude",
    model: "sonnet",
    ended: at(2, 15),
    ms: 60000,
    input: 1_000_000,
    cached: 900_000,
    output: 0,
    apiEstimate: null,
    ...extra,
  });
  const rows = [
    row({}),
    row({ ended: at(2, 9) }),
    row({ session: "b", agent: "local", model: "own", ended: at(1, 15) }),
  ];
  // Sonnet input costs 3 and cached input 0.3 dollars per million tokens.
  expect(cacheSavings(rows)).toBeCloseTo(2 * 0.9 * 2.7);
  const found = Object.fromEntries(
    highlights(rows, "API value").map((h) => [h.label, h]),
  );
  expect(found["Busiest day"].note).toBe("2 requests · $1.14");
  expect(found["Biggest conversation"].value).toBe("$1.14");
  expect(found["Average request"].value).toBe("$0.57");
  expect(found["Saved by reusing input"].value).toBe("$4.86");
  expect(found["Team helpers"]).toBeUndefined();
  expect(highlights([], "API value")).toEqual([]);
  // Nothing is made up for usage without a price.
  expect(highlights([rows[2]], "API value")).toEqual([]);

  const hours = byHour(rows, "Requests");
  expect([hours[9], hours[15], hours[3]]).toEqual([1, 2, null]);
});
