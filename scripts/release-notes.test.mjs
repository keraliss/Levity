import assert from "node:assert/strict";
import { test } from "node:test";
import {
  appNotes,
  filesOf,
  manifest,
  partOf,
  whatIsNew,
} from "./release-notes.mjs";

const merge = (title, labels = [], files = ["ui/main.tsx"], number = "7") => ({
  title,
  labels,
  files,
  number,
});

test("notes are grouped, without what users do not notice", () => {
  const notes = whatIsNew([
    merge("Fix a crash", ["bug"], undefined, undefined),
    merge("Open pictures", ["enhancement"], undefined, "14"),
    merge("Rename things", ["internal"]),
    merge("Explain more", [], ["README.md"]),
    merge("Start faster", ["performance"]),
  ]);
  assert.equal(
    notes,
    "### New\n- Open pictures (#14)\n\n### Improved\n- Start faster (#7)\n\n### Fixed\n- Fix a crash (#7)",
  );
  assert.equal(whatIsNew([]), "- Small improvements");
});

test("the app gets the notes of earlier versions too", () => {
  const text =
    "## What is new\r\n### New\r\n- Open pictures (#14)\r\n\r\n## Downloads for Mac\r\n- One";
  assert.equal(partOf(text), "### New\n- Open pictures (#14)");
  assert.equal(partOf("### Downloads\n- One"), "");
  assert.equal(
    appNotes([
      { version: "0.1.3", notes: "- Faster" },
      { version: "0.1.2", notes: partOf(text) },
      { version: "0.1.0", notes: "" },
    ]),
    "## 0.1.3\n- Faster\n\n## 0.1.2\n### New\n- Open pictures",
  );
});

test("latest.json names a signed file for every platform", () => {
  const latest = manifest({
    version: "0.1.3",
    notes: "- Faster",
    date: "2027-01-01T00:00:00.000Z",
    repository: "me/app",
    signatureOf: (file) => `signature of ${file}`,
  });
  assert.equal(Object.keys(latest.platforms).length, 6);
  assert.deepEqual(latest.platforms["linux-aarch64-deb"], {
    url: "https://github.com/me/app/releases/download/v0.1.3/Levity_0.1.3_arm64.deb",
    signature: "signature of Levity_0.1.3_arm64.deb",
  });
  assert.equal(new Set(Object.values(filesOf("0.1.3"))).size, 6);
});
