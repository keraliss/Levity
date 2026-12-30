import { useEffect, useMemo, useState } from "react";
import {
  ArrowUpRight,
  Bot,
  Check,
  Code2,
  GitMerge,
  Pencil,
  TriangleAlert,
  Undo2,
  X,
} from "lucide-react";
import {
  gitConflictFile,
  gitConflictResolve,
  type ConflictFile,
  type MergeKind,
  type MergeState,
} from "./chatApi";
import {
  chosenText,
  mergedText,
  parseConflicts,
  type Choice,
  type ConflictWork,
  type Part,
} from "./conflicts";
import { FileIcon } from "./EditorNavigation";
import { Code, languageOf, useHighlighter } from "./highlight";
import { sha256Hex } from "./sha256";

/** What to call the two sides. In a rebase git swaps them: "ours" is the new base. */
const names: Record<MergeKind, { ours: string; theirs: string }> = {
  merge: { ours: "yours", theirs: "theirs" },
  rebase: { ours: "the new base", theirs: "your commit" },
  "cherry-pick": { ours: "yours", theirs: "the picked commit" },
  revert: { ours: "yours", theirs: "the reverted version" },
  other: { ours: "the current version", theirs: "the incoming version" },
};
const capital = (text: string) => text[0].toUpperCase() + text.slice(1);
const activity: Record<MergeKind, string> = {
  merge: "merge",
  rebase: "rebase",
  "cherry-pick": "cherry-pick",
  revert: "revert",
  other: "",
};
/** The backend marks a file that changed on disk with `CONFLICT:`, which reads oddly here. */
const errorText = (e: unknown) =>
  String(e instanceof Error ? e.message : e).replace(/^CONFLICT:\s*/, "");
const files = (count: number) => `${count} ${count === 1 ? "file" : "files"}`;

/** Asks an agent to resolve the conflicts in `paths`. */
export function resolvePrompt(state: MergeState, paths: string[]) {
  const what = activity[state.kind];
  const doing = what
    ? `A git ${what}${state.other ? ` of \`${state.other}\`` : ""} stopped on conflicts`
    : "This repository has conflicts";
  return `${doing} in:\n${paths.map((p) => `- \`${p}\``).join("\n")}\n\nResolve them in the files: look at what each side wanted to change, keep the intention of both, and remove every conflict marker. Do not stage, commit, continue or abort anything; I check the result first. Then tell me briefly what you kept at each spot, and name the ones where the two sides really contradict each other.`;
}

/** The unfinished merge on top of the changes list. */
export function Conflicts({
  state,
  busy,
  onOpen,
  onAsk,
  onFinish,
  onAbort,
}: {
  state: MergeState;
  busy: boolean;
  onOpen: (path: string) => void;
  onAsk: () => void;
  onFinish: () => void;
  onAbort: () => void;
}) {
  const { kind, other, conflicts, outside } = state;
  const what = activity[kind];
  const left = conflicts.length + outside;
  return (
    <section className="conflicts" aria-label="Conflicts">
      <div className="conflicts-title">
        <GitMerge size={13} />
        <span>
          {what
            ? `${capital(what)}${other ? ` of ${other}` : ""} in progress`
            : "Conflicts"}
        </span>
      </div>
      <p>
        {!left
          ? `No conflicts left. Finish the ${what} to commit it.`
          : `${files(left)} changed on both sides. Choose what to keep.`}
        {outside > 0 &&
          ` ${files(outside)} outside this folder: open the top folder of the repository for ${outside === 1 ? "it" : "them"}.`}
      </p>
      {conflicts.map(({ path }) => (
        <button
          key={path}
          className="conflict-file"
          title={`Resolve ${path}`}
          onClick={() => onOpen(path)}
        >
          <FileIcon path={path} size={13} />
          <span>{path}</span>
          <TriangleAlert size={12} />
        </button>
      ))}
      <div className="conflicts-actions">
        {conflicts.length > 0 && (
          <button className="draft-ai-btn" onClick={onAsk}>
            <Bot size={12} />
            Let agent resolve
          </button>
        )}
        <span />
        {what && (
          <>
            <button
              className="secondary"
              title={`Cancel the ${what} and go back`}
              disabled={busy}
              onClick={onAbort}
            >
              Cancel
            </button>
            <button
              className="secondary finish"
              disabled={busy || left > 0}
              title={left ? "Resolve every file first" : undefined}
              onClick={onFinish}
            >
              Finish {what}
            </button>
          </>
        )}
      </div>
    </section>
  );
}

/** Lines shown around a conflict before the rest is folded. */
const NEAR = 4;

function Unchanged({
  text,
  first,
  last,
  lang,
  hl,
}: {
  text: string;
  first: boolean;
  last: boolean;
  lang: string;
  hl: ReturnType<typeof useHighlighter>;
}) {
  const [open, setOpen] = useState(false);
  const lines = text.replace(/\r?\n$/, "").split(/\r?\n/);
  const head = first ? 0 : NEAR;
  const tail = last ? 0 : NEAR;
  const hidden = lines.length - head - tail;
  const code = (from: number, to: number) =>
    to > from && (
      <pre>
        <Code code={lines.slice(from, to).join("\n")} lang={lang} hl={hl} />
      </pre>
    );
  if (open || hidden < 3) return code(0, lines.length) || null;
  return (
    <>
      {code(0, head)}
      <button className="conflict-fold" onClick={() => setOpen(true)}>
        Show {hidden} unchanged lines
      </button>
      {code(lines.length - tail, lines.length)}
    </>
  );
}

function Spot({
  part,
  count,
  side,
  choice,
  onChoice,
  lang,
  hl,
}: {
  part: Extract<Part, { spot: number }>;
  count: number;
  side: { ours: string; theirs: string };
  choice?: Choice;
  onChoice: (choice?: Choice) => void;
  lang: string;
  hl: ReturnType<typeof useHighlighter>;
}) {
  const block = (which: "ours" | "theirs", label: string) => (
    <div className={`conflict-side ${which}`}>
      <div>
        <b>{capital(side[which])}</b> {label}
      </div>
      <pre>
        {part[which] ? (
          <Code code={part[which].replace(/\r?\n$/, "")} lang={lang} hl={hl} />
        ) : (
          <i>Nothing: these lines were removed or never added</i>
        )}
      </pre>
    </div>
  );
  const result = choice && chosenText(part, choice);
  const edit = () =>
    onChoice({
      keep: "edit",
      text: (result ?? part.ours + part.theirs).replace(/\r\n/g, "\n"),
    });
  return (
    <section
      className={`conflict-spot ${choice ? "done" : ""}`}
      aria-label={`Conflict ${part.spot + 1}`}
    >
      <div className="conflict-spot-bar">
        <span>
          {choice ? <Check size={13} /> : <TriangleAlert size={13} />}
          Conflict {part.spot + 1} of {count}
        </span>
        {choice ? (
          <button onClick={() => onChoice(undefined)}>
            <Undo2 size={12} />
            Choose again
          </button>
        ) : (
          <>
            <button onClick={() => onChoice({ keep: "ours" })}>
              Keep {side.ours}
            </button>
            <button onClick={() => onChoice({ keep: "theirs" })}>
              Keep {side.theirs}
            </button>
            <button onClick={() => onChoice({ keep: "both" })}>
              Keep both
            </button>
          </>
        )}
        {choice?.keep !== "edit" && (
          <button onClick={edit}>
            <Pencil size={12} />
            Edit
          </button>
        )}
      </div>
      {!choice ? (
        <>
          {block("ours", part.oursName)}
          {block("theirs", part.theirsName)}
        </>
      ) : choice.keep === "edit" ? (
        <textarea
          autoFocus
          aria-label={`Text for conflict ${part.spot + 1}`}
          spellCheck={false}
          rows={Math.min(24, choice.text.split("\n").length + 1)}
          value={choice.text}
          onChange={(e) => onChoice({ keep: "edit", text: e.target.value })}
        />
      ) : (
        <pre className="conflict-result">
          {result ? (
            <Code code={result.replace(/\r?\n$/, "")} lang={lang} hl={hl} />
          ) : (
            <i>These lines are left out</i>
          )}
        </pre>
      )}
    </section>
  );
}

/** One file with conflicts: pick a side, both, or your own text at every spot. */
export function ConflictView({
  path,
  projectPath,
  state,
  version,
  work,
  onWork,
  onAsk,
  onSource,
  onEditor,
  onResolved,
  onClose,
}: {
  path: string;
  projectPath?: string;
  state: MergeState | null;
  /** Changes when the file may have changed on disk. */
  version: number;
  work?: ConflictWork;
  onWork: (work?: ConflictWork) => void;
  onAsk: () => void;
  onSource: () => void;
  onEditor: () => void;
  onResolved: () => void;
  onClose: () => void;
}) {
  const [file, setFile] = useState<ConflictFile | null>(null);
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const hl = useHighlighter();
  const lang = languageOf(path);
  const side = names[state?.kind ?? "other"];
  useEffect(() => {
    let live = true;
    gitConflictFile(path, projectPath).then(
      (next) => {
        if (!live) return;
        setError("");
        setFile((now) =>
          now && JSON.stringify(now) === JSON.stringify(next) ? now : next,
        );
      },
      (e) => {
        if (live) setError(errorText(e));
      },
    );
    return () => {
      live = false;
    };
  }, [path, projectPath, version]);
  const text = file?.text ?? null;
  const parsed = useMemo(() => parseConflicts(text ?? ""), [text]);
  // Choices belong to the text they were made for: a changed file starts over.
  const choices = work && work.base === text ? work.choices : {};
  const lost = Boolean(work && text !== null && work.base !== text);
  const made = Object.keys(choices).length;
  const setChoices = (next: Record<number, Choice>) =>
    onWork(
      Object.keys(next).length && text !== null
        ? { base: text, choices: next }
        : undefined,
    );
  const choose = (spot: number, choice?: Choice) => {
    const next = { ...choices };
    if (choice) next[spot] = choice;
    else delete next[spot];
    setChoices(next);
  };
  const chooseAll = (keep: "ours" | "theirs") =>
    setChoices(
      Object.fromEntries(
        Array.from({ length: parsed.spots }, (_, i) => [
          i,
          choices[i] ?? { keep },
        ]),
      ),
    );
  const resolve = async (how: "ours" | "theirs" | "text") => {
    setSaving(true);
    setError("");
    try {
      await gitConflictResolve({
        path,
        how,
        ...(how === "text"
          ? {
              text: mergedText(parsed.parts, choices),
              baseSha256: sha256Hex(text!),
            }
          : {}),
        ...(projectPath ? { projectPath } : {}),
      });
      onResolved();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setSaving(false);
    }
  };
  // Without both versions as text there is nothing to compare line by line.
  const wholeFile =
    file &&
    !parsed.spots &&
    (text === null || !file.hasOurs || !file.hasTheirs);
  const wholeButton = (which: "ours" | "theirs") => {
    const exists = which === "ours" ? file?.hasOurs : file?.hasTheirs;
    return (
      <button
        className="secondary"
        disabled={saving}
        onClick={() => void resolve(which)}
      >
        {exists ? "Keep " : "Delete the file, like "}
        {side[which]}
      </button>
    );
  };
  return (
    <div className="viewer conflict-viewer">
      <div className="viewer-bar diff-bar">
        <GitMerge size={14} />
        <span className="diff-path" title={path}>
          {path}
        </span>
        <b className="diff-badge">Conflict</b>
        {parsed.spots > 0 && (
          <span className="diff-stage-label" role="status">
            {parsed.spots - made} of {parsed.spots} left
          </span>
        )}
        <span className="diff-bar-spacer" />
        <button
          className="review"
          title="Let the agent resolve this file"
          disabled={!file}
          onClick={onAsk}
        >
          <Bot size={13} />
          Let agent resolve
        </button>
        {!wholeFile && file && (
          <button
            className="diff-action conflict-resolve"
            disabled={saving || made < parsed.spots || parsed.broken}
            title={
              made < parsed.spots
                ? "Choose what to keep at every conflict first"
                : "Save the file and mark it as resolved"
            }
            onClick={() => void resolve("text")}
          >
            <Check size={13} />
            Mark as resolved
          </button>
        )}
        {text !== null && (
          <button title="Edit as text" onClick={onSource}>
            <Code2 size={14} />
          </button>
        )}
        <button title="Open in external editor" onClick={onEditor}>
          <ArrowUpRight size={14} />
        </button>
        <button title="Close viewer" onClick={onClose}>
          <X size={15} />
        </button>
      </div>
      <div className="diff-body conflict-body">
        {error && (
          <div className="viewer-message error" role="alert">
            {error}
          </div>
        )}
        {lost && (
          <div className="conflict-note" role="status">
            The file changed on disk, so your choices here start over.
          </div>
        )}
        {!file ? (
          !error && <div className="viewer-message">Loading conflict…</div>
        ) : wholeFile ? (
          <div className="conflict-whole">
            <p>
              {file.hasOurs && file.hasTheirs
                ? "This file is not text, so only one version can stay."
                : !file.hasOurs && !file.hasTheirs
                  ? "Both sides removed or renamed this file."
                  : `Deleted in ${side[file.hasOurs ? "theirs" : "ours"]}, changed in ${side[file.hasOurs ? "ours" : "theirs"]}.`}
            </p>
            <div>
              {wholeButton("ours")}
              {(file.hasOurs || file.hasTheirs) && wholeButton("theirs")}
            </div>
            {text !== null && (
              <pre>
                <Code code={text} lang={lang} hl={hl} />
              </pre>
            )}
          </div>
        ) : (
          <>
            {parsed.broken ? (
              <div className="conflict-note" role="status">
                Some conflict markers have no end. Fix them with “Edit as text”.
              </div>
            ) : !parsed.spots ? (
              <div className="conflict-note" role="status">
                No conflict markers are left. Check the file, then mark it as
                resolved.
              </div>
            ) : (
              parsed.spots > 1 && (
                <div className="conflict-all">
                  For all that are left:
                  <button
                    disabled={made === parsed.spots}
                    onClick={() => chooseAll("ours")}
                  >
                    Keep {side.ours}
                  </button>
                  <button
                    disabled={made === parsed.spots}
                    onClick={() => chooseAll("theirs")}
                  >
                    Keep {side.theirs}
                  </button>
                </div>
              )
            )}
            {!parsed.spots ? (
              <pre>
                <Code code={text ?? ""} lang={lang} hl={hl} />
              </pre>
            ) : (
              parsed.parts.map((part, i) =>
                "text" in part ? (
                  <Unchanged
                    key={i}
                    text={part.text}
                    first={i === 0}
                    last={i === parsed.parts.length - 1}
                    lang={lang}
                    hl={hl}
                  />
                ) : (
                  <Spot
                    key={i}
                    part={part}
                    count={parsed.spots}
                    side={side}
                    choice={choices[part.spot]}
                    onChoice={(choice) => choose(part.spot, choice)}
                    lang={lang}
                    hl={hl}
                  />
                ),
              )
            )}
          </>
        )}
      </div>
    </div>
  );
}
