import { expect, test } from "@playwright/test";
import { mockDesktop } from "./mock";

test("Usage separates account quotas and API estimates from project activity", async ({
  page,
}) => {
  await mockDesktop(page);
  await page.goto("/");
  await page.getByRole("button", { name: "Usage", exact: true }).click();
  await expect(page.getByText(/No turns recorded/)).toBeVisible();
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
      { ...row, session: "other", project: "/b", apiEstimate: 0.42 },
      { ...row, ended: Date.now() - 15 * 86400000 },
    ];
  });
  await page.getByRole("button", { name: "Refresh", exact: true }).click();
  const totals = page.locator(".usage strong");
  await expect(totals).toHaveText(["450", "2", "1m 30s", "$0.42"]);
  await page.getByLabel("Usage project").selectOption("/a");
  await expect(totals).toHaveText(["300", "1", "1m 0s", "—"]);
  await expect(page.locator(".usage table tbody tr")).toHaveCount(1);
  await expect(page.getByText(/58.0% left/)).toHaveCount(3);
  await page.getByRole("button", { name: "Export CSV" }).click();
  await expect(page.getByText("Exported 2 turns.")).toBeVisible();
  const csv = await page.evaluate(
    () =>
      (window as any).__test.calls.find(
        (c: any) => c.command === "export_usage",
      ).args.csv,
  );
  expect(csv).toContain('"/a"');
  expect(csv).not.toContain('"/b"');
  await page.getByLabel("API budget ($)").fill("0.50");
  await page.getByRole("button", { name: "Save alerts" }).click();
  await expect(page.getByText(/80% budget reached/)).toBeVisible();
  await page.getByRole("button", { name: "30 days" }).click();
  await expect(totals).toHaveText(["450", "1", "1m 30s", "—"]);
  await expect(page.locator(".usage-bars div")).toHaveCount(30);
});
