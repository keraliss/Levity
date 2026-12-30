import { memo, useMemo, useState } from "react";
import {
  ArrowUpRight,
  Bot,
  Columns2,
  FileDiff as FileDiffIcon,
  Minus,
  Plus,
  RefreshCw,
  Rows2,
  X,
} from "lucide-react";
import type { DiffHunk, DiffLine, FileDiff } from "./chatApi";
import { languageOf, useHighlighter } from "./highlight";
import { isImage, Picture } from "./ImageView";
import { escapeHtml, hunkWordRanges, markHtml } from "./wordDiff";

/** Before on the left, after on the right, unless the user chose one column. */
const splitKey = "levity.diffView";

type Hl = { hl: ReturnType<typeof useHighlighter>; lang: string };

const statusText: Record<FileDiff["status"], string> = {
  modified: "Modified",
  added: "Added",
  deleted: "Deleted",
  renamed: "Renamed",
  untracked: "Untracked",
  binary: "Binary",
};

/** Plain unified-diff text, for handing to an agent. */
export function diffText(diff: FileDiff) {
  const head = `--- a/${diff.oldPath ?? diff.path}\n+++ b/${diff.path}`;
  const body = diff.hunks
    .map(
      (h) =>
        `${h.header}\n${h.lines
          .map(
            (l) =>
              `${l.kind === "add" ? "+" : l.kind === "del" ? "-" : " "}${l.text}`,
          )
          .join("\n")}`,
    )
    .join("\n");
  return `${head}\n${body}`;
}

const sign = (l: DiffLine) =>
  l.kind === "add" ? "+" : l.kind === "del" ? "−" : " ";

// Memoised: highlighting a hunk is the expensive part of showing a diff.
const Unified = memo(function Unified({
  hunk,
  hl,
  lang,
}: { hunk: DiffHunk } & Hl) {
  const words = useMemo(() => hunkWordRanges(hunk.lines), [hunk]);
  return (
    <>
      {hunk.lines.map((l, i) => {
        const ranges = words.get(i);
        const text = l.text || " ";
        const base = hl && lang ? hl(text, lang) : null;
        const html =
          ranges && ranges.length
            ? markHtml(
                base ?? escapeHtml(text),
                ranges,
                `diff-word ${l.kind === "add" ? "diff-word-add" : "diff-word-del"}`,
              )
            : base;
        return (
          <div className={`diff-line diff-${l.kind}`} key={i}>
            <span className="diff-no">{l.oldNo ?? ""}</span>
            <span className="diff-no">{l.newNo ?? ""}</span>
            <span className="diff-sign">{sign(l)}</span>
            {html === null ? (
              <code>{text}</code>
            ) : (
              <code className="hl" dangerouslySetInnerHTML={{ __html: html }} />
            )}
          </div>
        );
      })}
    </>
  );
});

const Split = memo(function Split({ hunk, hl, lang }: { hunk: DiffHunk } & Hl) {
  const words = useMemo(() => hunkWordRanges(hunk.lines), [hunk]);
  const rows = useMemo(() => {
    const out: {
      left?: { line: DiffLine; idx: number };
      right?: { line: DiffLine; idx: number };
    }[] = [];
    let i = 0;
    while (i < hunk.lines.length) {
      const l = hunk.lines[i];
      if (l.kind === "context") {
        out.push({ left: { line: l, idx: i }, right: { line: l, idx: i } });
        i++;
      } else {
        const dels: { line: DiffLine; idx: number }[] = [];
        const adds: { line: DiffLine; idx: number }[] = [];
        while (i < hunk.lines.length && hunk.lines[i].kind === "del") {
          dels.push({ line: hunk.lines[i], idx: i });
          i++;
        }
        while (i < hunk.lines.length && hunk.lines[i].kind === "add") {
          adds.push({ line: hunk.lines[i], idx: i });
          i++;
        }
        const n = Math.max(dels.length, adds.length);
        for (let k = 0; k < n; k++) {
          out.push({ left: dels[k], right: adds[k] });
        }
      }
    }
    return out;
  }, [hunk]);

  const renderCell = (
    side: "oldNo" | "newNo",
    cell?: { line: DiffLine; idx: number },
  ) => {
    if (!cell) {
      return (
        <div className="diff-split-cell diff-empty">
          <span className="diff-no" />
          <code />
        </div>
      );
    }
    const { line: l, idx } = cell;
    const ranges = words.get(idx);
    const text = l.text || " ";
    const base = hl && lang ? hl(text, lang) : null;
    const html =
      ranges && ranges.length
        ? markHtml(
            base ?? escapeHtml(text),
            ranges,
            `diff-word ${l.kind === "add" ? "diff-word-add" : "diff-word-del"}`,
          )
        : base;
    return (
      <div className={`diff-split-cell diff-${l.kind}`}>
        <span className="diff-no">{l[side] ?? ""}</span>
        {html === null ? (
          <code>{text}</code>
        ) : (
          <code className="hl" dangerouslySetInnerHTML={{ __html: html }} />
        )}
      </div>
    );
  };

  return (
    <div className="diff-split">
      {rows.map((r, idx) => (
        <div className="diff-split-row" key={idx}>
          {renderCell("oldNo", r.left)}
          {renderCell("newNo", r.right)}
        </div>
      ))}
    </div>
  );
});

export const DiffView = memo(function DiffView({
  path,
  projectPath,
  version,
  staged,
  diff,
  error,
  busy,
  onStage,
  onStageHunk,
  onReview,
  onRefresh,
  onEditor,
  onClose,
}: {
  path: string;
  projectPath?: string;
  /** Changes when the picture in the diff changed on disk. */
  version?: number;
  staged: boolean;
  diff?: FileDiff;
  error?: string;
  busy: boolean;
  onStage: () => void;
  onStageHunk?: (hunkIndex: number) => void;
  onReview: (text: string) => void;
  onRefresh: () => void;
  onEditor: () => void;
  onClose: () => void;
}) {
  const [split, setSplit] = useState(
    () => localStorage.getItem(splitKey) !== "unified",
  );
  const hl = useHighlighter();
  const lang = languageOf(path);
  const [added, removed] = useMemo(() => {
    const lines = diff?.hunks.flatMap((h) => h.lines) ?? [];
    return [
      lines.filter((l) => l.kind === "add").length,
      lines.filter((l) => l.kind === "del").length,
    ];
  }, [diff]);
  const status = diff?.status ?? "modified";
  return (
    <div className="viewer diff-viewer">
      <div className="viewer-bar diff-bar">
        <FileDiffIcon size={14} />
        <span className="diff-path" title={path}>
          {diff?.oldPath && diff.oldPath !== path && (
            <>
              <span className="muted">{diff.oldPath}</span> →{" "}
            </>
          )}
          {path}
        </span>
        {diff && <b className={`diff-badge ${status}`}>{statusText[status]}</b>}
        <span className="diff-stage-label">
          {staged ? "Staged" : "Working tree"}
        </span>
        {diff && (added > 0 || removed > 0) && (
          <span className="diff-counts">
            {added > 0 && <span className="plus">+{added}</span>}
            {removed > 0 && <span className="minus">−{removed}</span>}
          </span>
        )}
        <span className="diff-bar-spacer" />
        <button
          className="diff-action"
          title={split ? "Switch to unified diff" : "Switch to split diff"}
          onClick={() => {
            localStorage.setItem(splitKey, split ? "unified" : "split");
            setSplit(!split);
          }}
        >
          {split ? <Rows2 size={13} /> : <Columns2 size={13} />}
          {split ? "Unified" : "Split"}
        </button>
        <button
          className="diff-action"
          disabled={busy}
          title={staged ? "Unstage this file" : "Stage this file"}
          onClick={onStage}
        >
          {staged ? <Minus size={13} /> : <Plus size={13} />}
          {staged ? "Unstage" : "Stage"}
        </button>
        <button
          className="review"
          title="Send this diff to the agent for review"
          disabled={!diff || !diff.hunks.length}
          onClick={() => diff && onReview(diffText(diff))}
        >
          <Bot size={13} />
          Ask agent to review
        </button>
        <button
          title="Refresh diff"
          aria-label="Refresh diff"
          onClick={onRefresh}
        >
          <RefreshCw size={14} />
        </button>
        <button title="Open in external editor" onClick={onEditor}>
          <ArrowUpRight size={14} />
        </button>
        <button title="Close viewer" onClick={onClose}>
          <X size={15} />
        </button>
      </div>
      <div className="diff-body">
        {error ? (
          <div className="viewer-message error">{error}</div>
        ) : !diff ? (
          <div className="viewer-message">Loading diff…</div>
        ) : status === "binary" ? (
          isImage(path) ? (
            <div className="image-body">
              <Picture
                path={path}
                projectPath={projectPath}
                version={version}
                failure="Binary file — no text diff to show."
              />
            </div>
          ) : (
            <div className="viewer-message">
              Binary file — no text diff to show.
            </div>
          )
        ) : !diff.hunks.length ? (
          <div className="viewer-message">
            No {staged ? "staged" : "unstaged"} changes in this file.
          </div>
        ) : (
          diff.hunks.map((hunk, i) => (
            <section className="diff-hunk" key={i}>
              <div className="diff-hunk-header">
                <span>{hunk.header}</span>
                {onStageHunk && status !== "untracked" && (
                  <button
                    className="hunk-stage-btn"
                    disabled={busy}
                    title={staged ? "Unstage this hunk" : "Stage this hunk"}
                    onClick={() => onStageHunk(i)}
                  >
                    {staged ? <Minus size={11} /> : <Plus size={11} />}
                    {staged ? "Unstage hunk" : "Stage hunk"}
                  </button>
                )}
              </div>
              {split ? (
                <Split hunk={hunk} hl={hl} lang={lang} />
              ) : (
                <Unified hunk={hunk} hl={hl} lang={lang} />
              )}
            </section>
          ))
        )}
      </div>
    </div>
  );
});
