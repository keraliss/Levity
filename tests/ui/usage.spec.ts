import { expect, test } from "@playwright/test";
import { mockDesktop } from "./mock";

test("Usage separates account quotas and API estimates from project activity", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.evaluate(() => {
    const updatedAt = Date.now();
    (window as any).__test.cliUsage = {
      codex: {
        updatedAt,
        windows: [
          { label: "5h", usedPercent: 27 },
          { label: "7d", usedPercent: 5 },
        ],
      },
      agy: {
        updatedAt,
        windows: [],
        note: "https://accounts.google.com/signin?private",
      },
      claude: { updatedAt, windows: [] },
    };
  });
  await page.getByRole("button", { name: "Usage", exact: true }).click();
  await expect(
    page.getByRole("meter", { name: "Codex 5-hour limit remaining" }),
  ).toHaveAttribute("aria-valuenow", "73");
  await expect(page.getByText("95% left")).toBeVisible();
  await expect(page.getByText(/Sign in to Antigravity/)).toBeVisible();
  await expect(page.locator(".usage")).not.toContainText("accounts.google.com");
  await expect(page.locator(".usage")).not.toContainText("budget");
  await page.getByRole("button", { name: "Insights", exact: true }).click();
  await expect(page.getByText(/Your activity chart/)).toBeVisible();
  await page.evaluate(() => {
    const row = {
      agent: "claude",
      session: "chat",
      project: "/a",
      model: "haiku",
      ended: Date.now(),
      ms: 30000,
      input: 120,
      cached: 80,
      output: 30,
      apiEstimate: null,
    };
    (window as any).__test.usageHistory = [
      row,
      row,
      {
        ...row,
        agent: "codex",
        session: "other",
        project: "/b",
        apiEstimate: 0.42,
      },
      { ...row, ended: Date.now() - 15 * 86400000 },
    ];
  });
  await page.getByRole("button", { name: "Refresh", exact: true }).click();
  const totals = page.locator(".usage strong");
  await expect(totals).toHaveText(["450", "3", "2", "1m 30s", "$0.42"]);
  await expect(page.locator(".usage-value-card")).toContainText(
    "Estimated API value",
  );
  await expect(page.locator(".usage-value-card")).toContainText(
    "with unknown payment · 3 of 3 requests at standard API rates",
  );
  await expect(page.locator(".usage-value-card")).toContainText(
    "built-in rates",
  );
  await page.evaluate(() => {
    (window as any).__test.usagePrices = {
      updatedAt: new Date(2026, 2, 15).getTime(),
      models: { haiku: { input: 10, cached: 1, output: 50 } },
    };
  });
  await page.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect(page.locator(".usage-value-card")).toContainText(
    "rates updated",
  );
  // Costs come first: by agent in the card, then by project, sorted by cost.
  await expect(page.locator(".value-agents")).toContainText("Codex $0.42");
  const numbers = page.locator(".usage-breakdown tbody tr");
  await expect(numbers).toHaveCount(2);
  await expect(numbers.first()).toContainText(/^b\$0\.42\$0\.42150130s$/);
  await page
    .getByRole("button", { name: "Conversations", exact: true })
    .click();
  await expect(numbers.first()).toContainText("b · ");
  await page.getByRole("button", { name: "Projects", exact: true }).click();
  await expect(page.locator(".usage-highlights")).toContainText(
    "Biggest conversation",
  );
  await expect(
    page.getByRole("button", { name: "API value", exact: true }),
  ).toHaveAttribute("aria-pressed", "true");
  await page.getByRole("button", { name: "Requests", exact: true }).click();
  await expect(numbers.first()).toContainText(/^a/);
  await expect(page.locator(".usage-summary")).toContainText(
    "3 requests in 2 conversations · 1 active day",
  );
  await expect(
    page.getByLabel("Requests over time").locator(".usage-stack i"),
  ).toHaveCount(2);
  await expect(page.locator(".usage-axis")).toContainText("Claude 2");
  await expect(page.locator(".usage-axis")).toContainText("Codex 1");
  const ring = page.getByRole("img", { name: /Agents by Requests/ });
  await expect(ring).toHaveAccessibleName(/Claude 67%/);
  await ring.locator("..").locator(".insight-item").last().focus();
  await expect(ring).toHaveAccessibleName(/Codex 33%/);
  const help = page.getByRole("button", { name: "About Reported tokens" });
  await help.hover();
  await expect(page.getByRole("tooltip")).toContainText("small pieces of text");
  await page.keyboard.press("Escape");
  await expect(page.getByRole("tooltip")).toHaveCount(0);
  await page.getByRole("button", { name: "About Models" }).focus();
  await expect(page.getByRole("tooltip")).toContainText("AI engines");
  await page.keyboard.press("Escape");
  await expect(page.locator(".insight-item").first()).toContainText("67%");
  await page.getByText(/Label sessions across dates/).click();
  await page.locator(".usage-activity details select").selectOption("plan");
  await page.getByRole("button", { name: "Plan", exact: true }).click();
  await expect(totals).toHaveText(["300", "2", "1", "1m 0s"]);
  await page.getByLabel("Usage project").selectOption("/a");
  await expect(totals).toHaveText(["300", "2", "1", "1m 0s"]);
  await expect(page.locator(".request-toggle")).not.toBeVisible();
  await page.getByText("Technical details", { exact: true }).click();
  await expect(
    page.locator(".usage-activity details table tbody tr"),
  ).toHaveCount(1);
  await page.locator(".request-toggle").click();
  await expect(page.locator(".request-record")).toHaveCount(2);
  await expect(page.locator(".request-record").first()).toContainText(
    "Cached input · 80 tokens",
  );
  await expect(page.locator(".request-record").first()).toContainText(
    "plan (your label)",
  );

  await page.getByRole("button", { name: "Export CSV" }).click();
  await page.getByRole("button", { name: "Save full CSV" }).click();
  await expect(page.getByText("Exported 2 turns.")).toBeVisible();
  const csv = await page.evaluate(
    () =>
      (window as any).__test.calls.find(
        (c: any) => c.command === "export_usage",
      ).args.csv,
  );
  expect(csv).toContain('"/a"');
  expect(csv).not.toContain('"/b"');
  await page.getByRole("button", { name: "30 days" }).click();
  await expect(totals).toHaveText(["450", "3", "1", "1m 30s"]);
  await expect(page.getByLabel(/over time/).locator("> div")).toHaveCount(30);
  await page.getByRole("button", { name: "API costs", exact: true }).click();
  await expect(page.locator(".usage-value-card")).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "API value", exact: true }),
  ).toHaveCount(0);
  await expect(totals).toHaveText(["150", "1", "1", "30s", "$0.42"]);
  await page.getByLabel(/API budget/).fill("0.50");
  await page.getByRole("button", { name: "Save budget" }).click();
  await expect(page.getByText(/80% budget reached/)).toBeVisible();
});

test("History defaults on and lets users stop, limit and erase recording", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.getByRole("button", { name: "Usage", exact: true }).click();
  await page.getByText(/Local history on/).click();
  const record = page.getByLabel("Record usage on this device");
  await expect(record).toBeChecked();
  await record.uncheck();
  await expect(page.getByText(/Recording is off/)).toBeVisible();
  await page.getByLabel("Keep history").selectOption("7");
  await page.getByRole("button", { name: "Apply limit" }).click();
  await expect(page.getByLabel("Keep history")).toHaveValue("7");
  await page.getByRole("button", { name: "Delete history" }).click();
  await page
    .getByRole("alertdialog")
    .getByRole("button", { name: "Delete history" })
    .click();
  await expect(page.getByText("Usage history deleted.")).toBeVisible();
  await expect(record).not.toBeChecked();
});

test.describe("in India", () => {
  test.use({ locale: "en-IN" });
  test("token counts use international units and missing data is a dash", async ({
    page,
  }) => {
    await mockDesktop(page);
    await page.goto("/");
    await page.evaluate(() => {
      const row = {
        agent: "claude",
        session: "chat",
        project: "/a",
        model: "haiku",
        ended: Date.now(),
        ms: 30000,
        input: 163_000_000,
        cached: 80,
        output: 342_922,
        apiEstimate: null,
      };
      const missing = { input: null, cached: null, output: null };
      (window as any).__test.usageHistory = [
        row,
        { ...row, agent: "agy", session: "silent", model: "", ...missing },
      ];
    });
    await page.getByRole("button", { name: "Usage", exact: true }).click();
    await page.getByRole("button", { name: "Insights", exact: true }).click();
    const total = page.locator(".usage strong").first();
    await expect(total).toHaveText("163M");
    await expect(total).toHaveAttribute("title", "163,342,922 tokens");
    const hours = page.locator(".usage-trend", { hasText: "Time of day" });
    await expect(hours).toContainText("Bars show API value");
    await page.getByRole("button", { name: "Tokens", exact: true }).click();
    await expect(hours).toContainText("Bars show tokens");
    const gemini = page.locator(".insight-item", { hasText: "Gemini" }).first();
    await expect(gemini.locator("b")).toHaveText("—");
    await expect(page.locator(".usage-activity")).toContainText(
      "Some requests have no token count",
    );
    await page.getByText("Technical details", { exact: true }).click();
    const sessions = page.locator(".usage-activity details table tbody tr");
    await expect(sessions.first()).toContainText("163,342,922");
    await expect(sessions.last().locator("td").last()).toHaveText("—");
    await expect(page.locator(".usage")).not.toContainText(/\d(Cr|L)\b/);
  });
});
