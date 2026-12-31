import { test, expect, type Page } from "@playwright/test";
import { mockDesktop } from "./mock";

/** Visible text that hardly differs from what is behind it, in the WCAG contrast ratio. */
const unreadable = (page: Page) =>
  page.evaluate(() => {
    type Color = [number, number, number, number];
    // Let the browser turn oklch(), color-mix() and the rest into plain numbers.
    const paint = document
      .createElement("canvas")
      .getContext("2d", { willReadFrequently: true })!;
    const parse = (value: string): Color => {
      paint.clearRect(0, 0, 1, 1);
      paint.fillStyle = value;
      paint.fillRect(0, 0, 1, 1);
      const [r, g, b, a] = paint.getImageData(0, 0, 1, 1).data;
      return [r, g, b, a / 255];
    };
    const over = (top: Color, below: Color): Color => {
      const mix = (i: 0 | 1 | 2) => top[i] * top[3] + below[i] * (1 - top[3]);
      return [mix(0), mix(1), mix(2), 1];
    };
    const light = (c: Color) => {
      const [r, g, b] = c.slice(0, 3).map((v) => {
        const x = v / 255;
        return x <= 0.04 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4;
      });
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    const found = new Set<string>();
    for (const el of document.querySelectorAll<HTMLElement>("body *")) {
      const text = [...el.childNodes]
        .filter((n) => n.nodeType === Node.TEXT_NODE)
        .map((n) => n.textContent!.trim())
        .join("");
      if (!text || !el.getClientRects().length) continue;
      if (el.closest(".xterm, :disabled, [aria-hidden=true]")) continue;
      const layers: Color[] = [];
      let gradient = false;
      for (let e: HTMLElement | null = el; e; e = e.parentElement) {
        const style = getComputedStyle(e);
        // Text on a gradient is an accent button; its colors are chosen together.
        if (style.backgroundImage !== "none" && e !== document.body)
          gradient ||= !layers.some((l) => l[3] > 0.7) && e.matches("button");
        layers.push(parse(style.backgroundColor));
        if (layers.at(-1)![3] === 1) break;
      }
      if (gradient) continue;
      const back = layers.reduceRight<Color>(
        (below, layer) => over(layer, below),
        [240, 243, 250, 1],
      );
      const style = getComputedStyle(el);
      if (Number(style.opacity) < 1) continue;
      const [a, b] = [light(over(parse(style.color), back)), light(back)];
      const ratio = (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
      if (ratio < 2)
        found.add(
          `${ratio.toFixed(1)} ${el.tagName}.${el.className} "${text.slice(0, 20)}"`,
        );
    }
    return [...found];
  });

const screens: Record<string, (page: Page) => Promise<unknown>> = {
  "an answer": async (page) => {
    const box = page.getByRole("textbox", { name: "Message", exact: true });
    await box.fill("hello");
    await box.press("Enter");
    await expect(page.locator(".msg-assistant strong").last()).toBeVisible();
  },
  "a working team": async (page) => {
    const box = page.getByRole("textbox", { name: "Message", exact: true });
    await box.fill("stuck");
    await box.press("Enter");
    await page.waitForFunction(() => (window as any).__test.send);
    await page.evaluate(() => {
      const helper = (status: string) => ({
        id: status,
        helper: "codex",
        title: `Part ${status}`,
        files: "ui",
        toolUses: 1,
        status,
        canStop: true,
        startedAt: Date.now() - 1000,
        report: "Built **it**.",
      });
      (window as any).__test.send({
        type: "team",
        helpers: ["running", "completed", "failed"].map(helper),
      });
    });
    // The animated "Working…" has no color of its own to measure.
    await page.evaluate(() => {
      (window as any).__test.send({ type: "turn_end", ms: 1 });
      (window as any).__test.send({ type: "state", state: "idle" });
    });
    await page.getByRole("button", { name: /Part completed/ }).click();
    await expect(page.locator(".team-report")).toBeVisible();
  },
  "the command palette": async (page) => {
    await page.keyboard.press("Meta+k");
    await expect(page.locator(".palette-item").first()).toBeVisible();
  },
  settings: (page) => page.getByTitle(/^Settings/).click(),
  history: async (page) => {
    await page.getByRole("button", { name: "Past", exact: true }).click();
    await expect(page.locator(".history-title").first()).toBeVisible();
  },
  branches: (page) => page.locator(".branch-btn").click(),
  projects: (page) => page.locator(".workspace-button").click(),
  "a file": async (page) => {
    await page.locator(".tree-row").getByText("alpha.ts").click();
    await expect(page.locator(".cm-content")).toContainText("value");
  },
  "a diff": async (page) => {
    await page.locator(".change-row, .change").getByText("alpha.ts").click();
    await expect(page.locator(".diff-split-row").first()).toBeVisible();
  },
  "the local agent": async (page) => {
    await page.getByRole("button", { name: "New agent", exact: true }).click();
    await page.getByRole("button", { name: "New Local" }).click();
    await expect(
      page.locator(".model-name").filter({ visible: true }),
    ).toBeVisible();
  },
};

for (const theme of ["paper", "porcelain"])
  for (const [name, open] of Object.entries(screens))
    test(`the light theme ${theme} keeps ${name} readable`, async ({
      page,
    }) => {
      await page.addInitScript(
        (theme) => localStorage.setItem("levity.theme.v3", theme),
        theme,
      );
      await mockDesktop(page);
      await page.goto("/");
      await expect(page.locator(".chat-panel").first()).toBeVisible();
      await open(page);
      await page.mouse.move(700, 5);
      await expect.poll(() => unreadable(page)).toEqual([]);
    });
