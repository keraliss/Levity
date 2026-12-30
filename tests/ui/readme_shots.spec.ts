import { test, expect, type Page } from "@playwright/test";
import { mockDesktop } from "./mock";

// Takes the pictures of the README with a made-up project:
// `LEVITY_README=docs/images npx playwright test readme_shots`.
const dir = process.env.LEVITY_README;
test.skip(!dir, "set LEVITY_README to a folder to take the README pictures");
test.use({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2 });

const shot = (page: Page, name: string) =>
  page.screenshot({ path: `${dir}/${name}.png`, animations: "disabled" });
const message = (page: Page) =>
  page.getByRole("textbox", { name: "Message", exact: true });

const source = `use std::path::{Path, PathBuf};

use crate::tile::{Tile, TileError};

/// Map tiles on disk, so a trail still opens without a connection.
pub struct TileCache {
    root: PathBuf,
    max_bytes: u64,
}

impl TileCache {
    pub fn new(root: impl AsRef<Path>, max_bytes: u64) -> Self {
        Self { root: root.as_ref().to_path_buf(), max_bytes }
    }

    /// Returns the saved tile, or downloads and saves it first.
    pub fn get(&self, tile: Tile) -> Result<Vec<u8>, TileError> {
        let path = self.path_of(tile);
        if let Ok(bytes) = std::fs::read(&path) {
            return Ok(bytes);
        }
        let bytes = tile.download()?;
        self.save(&path, &bytes)?;
        Ok(bytes)
    }
}
`;

const diff = {
  path: "src/cache.rs",
  status: "modified",
  hunks: [
    {
      header: "@@ -14,6 +14,11 @@ impl TileCache",
      oldStart: 14,
      oldLines: 6,
      newStart: 14,
      newLines: 11,
      lines: [
        [
          "context",
          "    /// Returns the saved tile, or downloads and saves it first.",
        ],
        ["del", "    pub fn get(&self, tile: Tile) -> Vec<u8> {"],
        [
          "add",
          "    pub fn get(&self, tile: Tile) -> Result<Vec<u8>, TileError> {",
        ],
        ["context", "        let path = self.path_of(tile);"],
        ["del", "        std::fs::read(&path).unwrap()"],
        ["add", "        if let Ok(bytes) = std::fs::read(&path) {"],
        ["add", "            return Ok(bytes);"],
        ["add", "        }"],
        ["add", "        let bytes = tile.download()?;"],
        ["add", "        self.save(&path, &bytes)?;"],
        ["add", "        Ok(bytes)"],
        ["context", "    }"],
        ["context", ""],
      ],
    },
    {
      header: "@@ -31,4 +36,6 @@ impl TileCache",
      oldStart: 31,
      oldLines: 4,
      newStart: 36,
      newLines: 6,
      lines: [
        [
          "context",
          "    fn save(&self, path: &Path, bytes: &[u8]) -> Result<(), TileError> {",
        ],
        ["del", "        std::fs::write(path, bytes)?;"],
        ["add", '        let part = path.with_extension("part");'],
        ["add", "        std::fs::write(&part, bytes)?;"],
        ["add", "        std::fs::rename(&part, path)?;"],
        ["context", "        self.trim_to(self.max_bytes)"],
        ["context", "    }"],
      ],
    },
  ].map((hunk) => {
    let oldNo = hunk.oldStart;
    let newNo = hunk.newStart;
    return {
      ...hunk,
      lines: hunk.lines.map(([kind, text]) => ({
        kind,
        text,
        ...(kind !== "add" && { oldNo: oldNo++ }),
        ...(kind !== "del" && { newNo: newNo++ }),
      })),
    };
  }),
};

/** Opens the sample project. Chats stay silent, so each test plays the agents itself. */
async function open(page: Page, theme = "levity") {
  await mockDesktop(page);
  await page.addInitScript(
    ({ source, diff, theme }) => {
      localStorage.setItem("levity.theme.v3", theme);
      const w = window as any;
      const file = (path: string) => ({
        name: path.split("/").pop(),
        path,
        directory: false,
      });
      const folder = (path: string) => ({ ...file(path), directory: true });
      const files: Record<string, any[]> = {
        "": [
          folder("assets"),
          folder("src"),
          folder("tests"),
          file("AGENTS.md"),
          file("Cargo.lock"),
          file("Cargo.toml"),
          file("README.md"),
        ],
        src: ["cache.rs", "main.rs", "map.rs", "route.rs", "tile.rs"].map((n) =>
          file(`src/${n}`),
        ),
        tests: ["offline.rs", "routes.rs"].map((n) => file(`tests/${n}`)),
      };
      Object.assign(w.__test, {
        onListFiles: (args: any) => files[args.path ?? ""] ?? [],
        onReadFile: () => source,
        onGitStatus: () =>
          "## offline-maps...origin/offline-maps [ahead 1]\0M  src/tile.rs\0 M src/cache.rs\0 M src/map.rs\0?? tests/offline.rs\0",
      });
      const invoke = w.__TAURI_INTERNALS__.invoke;
      w.__TAURI_INTERNALS__.invoke = async (command: string, args: any) => {
        if (command === "workspace")
          return { name: "trailmap", path: "/home/me/trailmap" };
        if (command === "git_file_diff") return diff;
        if (command === "git_log")
          return [
            ["Save tiles under a temporary name", 1],
            ["Show how much space a trail uses", 3],
            ["Read the map size from the settings", 30],
            ["Draw trails with smoother lines", 50],
            ["Add a scale to the map", 52],
          ].map(([subject, hours], i) => ({
            id: `a1b2c3${i}`,
            subject,
            author: "Sam",
            time: Date.now() / 1000 - Number(hours) * 3600,
          }));
        if (command === "chat_send") {
          w.__test.calls.push({ command, args });
          return null;
        }
        return invoke(command, args);
      };
    },
    { source, diff, theme },
  );
  await page.goto("/");
  await expect(page.locator(".folder-label")).toContainText("trailmap");
  await page.getByText("src", { exact: true }).first().click();
  await expect(page.getByText("cache.rs").first()).toBeVisible();
}

const play = (page: Page, session: string, events: any[]) =>
  page.evaluate(
    ({ session, events }) =>
      events.forEach((event) =>
        (window as any).__test.emit("chat-event", { session, event }),
      ),
    { session, events },
  );

/** Sends a message in the open chat and returns the id of its session. */
async function ask(page: Page, text: string) {
  await message(page).fill(text);
  await message(page).press("Enter");
  const session = () =>
    page.evaluate(
      (text) =>
        (window as any).__test.calls.find(
          (call: any) =>
            call.command === "chat_send" && call.args.text === text,
        )?.args.id,
      text,
    );
  await expect.poll(session).toBeTruthy();
  return (await session()) as string;
}

const newTab = async (page: Page, name: RegExp) => {
  await page.getByRole("button", { name: "New agent", exact: true }).click();
  await page.getByRole("button", { name }).click();
};

const say = (id: string, text: string) => [
  { type: "assistant_start", id },
  { type: "delta", id, text },
  { type: "assistant_end", id },
];
const tool = (
  callId: string,
  name: string,
  args: object,
  summary: string,
  output = "ok",
) => [
  { type: "tool_call", callId, name, args, summary },
  { type: "tool_result", callId, output, status: "ok" },
];
const working = { type: "state", state: "working" };
const agent = (
  id: string,
  title: string,
  activity: string,
  toolUses: number,
  tokens: number,
  seconds: number,
) => ({
  id,
  callId: id,
  kind: "agent",
  title,
  agentType: "Explore",
  toolUses,
  tokens,
  background: true,
  status: "running",
  activity,
  startedAt: Date.now() - seconds * 1000,
});

/** Three agents in one folder: Codex and Antigravity in the background, Claude in front. */
async function busy(page: Page) {
  await newTab(page, /^New Codex/);
  const tests = "Write tests for opening a trail without a connection";
  const codex = await ask(page, tests);
  await play(page, codex, [working, { type: "user", text: tests }]);
  await newTab(page, /^New Antigravity/);
  const review = "Review the tile downloader";
  const agy = await ask(page, review);
  await play(page, agy, [working, { type: "user", text: review }]);
  await page
    .getByRole("button", { name: /^Claude 1/ })
    .first()
    .click();
  const text = "Make saved trails open offline. Keep the map tiles on disk.";
  const claude = await ask(page, text);
  await play(page, claude, [
    working,
    { type: "user", text },
    ...say(
      "a1",
      "I'll check how tiles are loaded today, then add a cache on disk.",
    ),
    ...tool("t1", "Read", { file_path: "src/tile.rs" }, "src/tile.rs"),
    ...tool("t2", "Grep", { pattern: "download\\(" }, "download\\("),
    ...tool(
      "t3",
      "Edit",
      {
        file_path: "src/cache.rs",
        old_string: "        std::fs::read(&path).unwrap()",
        new_string:
          "        if let Ok(bytes) = std::fs::read(&path) {\n            return Ok(bytes);\n        }\n        let bytes = tile.download()?;",
      },
      "src/cache.rs",
    ),
    ...tool(
      "t4",
      "Bash",
      { command: "cargo test cache" },
      "cargo test cache",
      "test result: ok. 9 passed; 0 failed",
    ),
    ...say(
      "a2",
      "Trails now open from the cache first. Two agents are checking the rest:\n\n- **Reads:** a saved tile is used without touching the network.\n- **Writes:** a tile is saved under a temporary name, so a lost connection never leaves half a file.",
    ),
    {
      type: "tasks",
      tasks: [
        agent(
          "g1",
          "Find other places that download tiles",
          "Reading src/map.rs",
          14,
          38200,
          48,
        ),
        agent(
          "g2",
          "Check how much space a long trail needs",
          "Running cargo bench",
          6,
          17900,
          31,
        ),
      ],
    },
  ]);
  return claude;
}

async function terminal(page: Page) {
  await page.evaluate(() => {
    const line = "\x1b[33m~/trailmap\x1b[0m \x1b[90moffline-maps\x1b[0m $ ";
    const text = [
      `${line}cargo test`,
      "   \x1b[32mCompiling\x1b[0m trailmap v0.4.0",
      "    \x1b[32mFinished\x1b[0m `test` profile in 3.42s",
      "running 24 tests",
      "test cache::tests::opens_without_a_connection ... \x1b[32mok\x1b[0m",
      "test cache::tests::keeps_the_newest_tiles ... \x1b[32mok\x1b[0m",
      "test result: \x1b[32mok\x1b[0m. 24 passed; 0 failed",
      line,
    ].join("\r\n");
    (window as any).__test.emit("pty-data", {
      id: 1,
      data: Array.from(new TextEncoder().encode(text)),
    });
  });
  await page.waitForTimeout(300);
}

test("overview", async ({ page }) => {
  await open(page);
  await busy(page);
  await terminal(page);
  await shot(page, "overview");
});

test("question", async ({ page }) => {
  await open(page);
  const claude = await busy(page);
  await play(page, claude, [
    {
      type: "approval",
      callId: "q1",
      name: "AskUserQuestion",
      args: {
        questions: [
          {
            question: "What should happen when the cache is full?",
            header: "Full cache",
            multiSelect: false,
            options: [
              {
                label: "Remove the oldest tiles",
                description: "Always room for new trails",
              },
              {
                label: "Stop saving",
                description: "Saved trails are never touched",
              },
              {
                label: "Ask me each time",
                description: "Shows how much space each trail uses",
              },
            ],
          },
        ],
      },
      summary: "What should happen when the cache is full?",
    },
    { type: "state", state: "waiting" },
  ]);
  await page.keyboard.press("Meta+j");
  await page.waitForTimeout(300);
  await shot(page, "question");
});

test("diff", async ({ page }) => {
  await open(page);
  await busy(page);
  await terminal(page);
  await page
    .locator(".change-row button", { hasText: "cache.rs" })
    .first()
    .click();
  await expect(page.locator(".diff-body code.hl").first()).toBeVisible();
  await shot(page, "diff");
});

test.describe("themes", () => {
  test.use({ deviceScaleFactor: 1 });
  for (const theme of ["paper", "aurora", "tokyo", "emerald"])
    test(theme, async ({ page }) => {
      await open(page, theme);
      await busy(page);
      await terminal(page);
      await shot(page, `theme-${theme}`);
    });
});
