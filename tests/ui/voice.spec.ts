import { expect, test, type Page } from "@playwright/test";
import { mockDesktop } from "./mock";

const start = async (page: Page, voice: Record<string, unknown>) => {
  await mockDesktop(page);
  await page.addInitScript((voice) => {
    const w = window as any;
    const t = (w.__test.voice = {
      status: { installed: true, percent: null, problem: null },
      text: "add a test",
      calls: [],
      ...voice,
    });
    const api = w.__TAURI_INTERNALS__;
    const invoke = api.invoke;
    t.tell = (status: any) => {
      t.status = { ...t.status, ...status };
      w.__test.emit("voice-status", t.status);
    };
    api.invoke = async (command: string, args: any) => {
      if (!command.startsWith("voice_")) return invoke(command, args);
      if (command !== "voice_level") t.calls.push(command);
      if (command === "voice_status") return t.status;
      if (command === "voice_download") return t.tell({ percent: 0 });
      if (command === "voice_download_cancel") return t.tell({ percent: null });
      if (command === "voice_level") return 0.5;
      if (command === "voice_transcribe") {
        if (args.finish) return { text: t.text, complete: true, end: 300 };
        const result = t.previews?.shift();
        if (result?.delay)
          await new Promise((resolve) => (t.release = resolve));
        return result ?? { text: "", complete: false, end: args.offset };
      }
      if (command !== "voice_start") return null;
      if (t.denied) throw t.denied;
      return 7;
    };
  }, voice);
  await page.goto("/");
  await expect(mic(page)).toBeEnabled();
};
const mic = (page: Page) =>
  page.getByRole("button", { name: "Voice input", exact: true });
const stop = (page: Page) =>
  page.getByRole("button", { name: "Stop dictation" });
const popup = (page: Page) => page.getByRole("dialog", { name: "Voice input" });
const message = (page: Page) =>
  page.getByRole("textbox", { name: "Message", exact: true });
const calls = (page: Page) =>
  page.evaluate(() => (window as any).__test.voice.calls);
const tell = (page: Page, status: Record<string, unknown>) =>
  page.evaluate((s) => (window as any).__test.voice.tell(s), status);

test("the first click offers the model, then recording can start", async ({
  page,
}) => {
  await start(page, {
    status: { installed: false, percent: null, problem: null },
  });
  await mic(page).click();
  await expect(popup(page)).toContainText("190 MB");
  // Nothing is downloaded before the user says so.
  expect(await calls(page)).toEqual(["voice_status"]);

  const download = popup(page).getByRole("button", { name: /Download/ });
  await download.click();
  await tell(page, { percent: 42 });
  await expect(popup(page)).toContainText("Downloading… 42%");
  await popup(page).getByRole("button", { name: "Cancel" }).click();
  await tell(page, { problem: "The download is damaged. Try again." });
  await expect(popup(page)).toContainText("damaged");

  await download.click();
  await tell(page, { installed: true, percent: null, problem: null });
  await popup(page).getByRole("button", { name: "Start speaking" }).click();
  await expect(stop(page)).toBeVisible();
  await expect(popup(page)).toBeHidden();
});

test("spoken text lands at the cursor and is not sent", async ({ page }) => {
  await start(page, {});
  await message(page).fill("Please today");
  await message(page).evaluate((el: HTMLTextAreaElement) =>
    el.setSelectionRange(6, 6),
  );
  await mic(page).click();
  await expect(page.locator(".voice-time")).toHaveText("0:00");
  await stop(page).click();
  await expect(message(page)).toHaveValue("Please add a test today");
  await expect(message(page)).toBeFocused();
  expect(await calls(page)).toEqual([
    "voice_status",
    "voice_start",
    "voice_transcribe",
  ]);
});

test("Escape throws the recording away", async ({ page }) => {
  await start(page, {});
  await mic(page).click();
  await expect(stop(page)).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(mic(page)).toBeVisible();
  await expect(message(page)).toHaveValue("");
  expect((await calls(page)).at(-1)).toBe("voice_cancel");
});

test("silence and a refused microphone are explained", async ({ page }) => {
  await start(page, { text: "" });
  await mic(page).click();
  await stop(page).click();
  await expect(popup(page)).toContainText("No speech was heard");
  await page.evaluate(() => {
    (window as any).__test.voice.denied = "Levity may not use the microphone.";
  });
  await mic(page).click();
  await mic(page).click();
  await expect(popup(page)).toContainText("may not use the microphone");
});

test("a live correction survives the next phrase and Stop", async ({
  page,
}) => {
  await start(page, {
    previews: [
      { text: "add", end: 50 },
      { text: "add a test", end: 100 },
      { text: "today", end: 200, complete: true },
    ],
    text: "please",
  });
  await mic(page).click();
  const box = message(page);
  await expect(box).toHaveValue("add");
  await expect(box).toHaveValue("add a test");
  await box.fill("add two tests");
  await box.press("Enter");
  await expect(box).toHaveValue("add two tests today");
  await stop(page).click();
  await expect(box).toHaveValue("add two tests today please");
});

test("cancel restores the draft and ignores late previews", async ({
  page,
}) => {
  await start(page, {
    previews: [
      { text: "new words", end: 50 },
      { text: "late", end: 100, delay: 300 },
    ],
  });
  await message(page).fill("original");
  await mic(page).click();
  await expect(message(page)).toHaveValue("original new words");
  await expect
    .poll(async () => (await calls(page)).length)
    .toBeGreaterThanOrEqual(4);
  await page.keyboard.press("Escape");
  await expect(mic(page)).toBeVisible();
  await page.evaluate(() => (window as any).__test.voice.release());
  await expect(message(page)).toHaveValue("original");
});
