import { zoomAction } from "./zoom";
import {
  useLayoutEffect,
  useCallback,
  useDeferredValue,
  lazy,
  Suspense,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Compartment, EditorState, StateEffect } from "@codemirror/state";
import {
  EditorView,
  drawSelection,
  highlightActiveLine,
  highlightActiveLineGutter,
  keymap,
  lineNumbers,
} from "@codemirror/view";
import {
  defaultKeymap,
  history,
  historyKeymap,
  indentWithTab,
} from "@codemirror/commands";
import {
  HighlightStyle,
  bracketMatching,
  foldGutter,
  indentOnInput,
  syntaxHighlighting,
  defaultHighlightStyle,
} from "@codemirror/language";
import { searchKeymap, highlightSelectionMatches } from "@codemirror/search";
import { oneDark } from "@codemirror/theme-one-dark";
import { tags } from "@lezer/highlight";
import { useDefinitions, type Navigation } from "./DefinitionNavigation";
import { fileLanguage } from "./definitions";
import { indentationMarkers } from "@replit/codemirror-indentation-markers";
import { bracketColors, changeGutter } from "./editorDecorations";
import { EditorNavigation } from "./EditorNavigation";
import { InlineEdit, type EditTarget } from "./InlineEdit";
import { call } from "./ipc";
import { hasModifier, shortcut } from "./keys";
import {
  ArrowUpRight,
  Check,
  Image as ImageIcon,
  WrapText,
  WandSparkles,
  Minus,
  Plus,
  RefreshCw,
  Save,
  Sparkles,
  X,
} from "lucide-react";

const MarkdownPreview = lazy(() =>
  import("./MarkdownPreview").then((m) => ({ default: m.MarkdownPreview })),
);
type Mode = "Code" | "Split" | "Preview";
export type EditorMemory = {
  anchor: number;
  head: number;
  scrollTop: number;
  scrollLeft: number;
  mode: Mode;
  previewTop: number;
  seq?: number;
  accepted: string[];
};
const fontKey = "levity.editor.fontSize";
const defaultSize = 13;
const minSize = 10;
const maxSize = 32;

function readFontSize() {
  const size = Number(localStorage.getItem(fontKey));
  return Number.isInteger(size) && size >= minSize && size <= maxSize
    ? size
    : defaultSize;
}

// The shell mode tags both assignments and $expansions as definitions.
const shellColors = syntaxHighlighting(
  HighlightStyle.define([
    { tag: tags.definition(tags.variableName), color: "#61afef" },
  ]),
);

/** Light themes use CodeMirror's own colors, which are made for a light page. */
const syntaxColors = () =>
  document.documentElement.style.colorScheme === "light" ? [] : oneDark;

const levityTheme = EditorView.theme(
  {
    "&": {
      height: "100%",
      backgroundColor: "#151515",
      color: "var(--text-primary, #e0e0e0)",
      fontSize: "inherit",
      fontFamily: '"SFMono-Regular", Menlo, Monaco, Consolas, monospace',
    },
    ".cm-scroller": {
      overflow: "auto",
      lineHeight: "1.6",
    },
    ".cm-gutters": {
      backgroundColor: "#151515",
      color: "var(--text-faint, #5e5e5e)",
      borderRight: "1px solid var(--island-border, #262626)",
      paddingRight: "4px",
    },
    ".cm-activeLineGutter": {
      backgroundColor: "var(--bg-hover, #1e1e1e)",
      color: "var(--text-secondary, #b0b0b0)",
    },
    ".cm-activeLine": {
      backgroundColor: "var(--bg-hover, rgba(255, 255, 255, 0.04))",
    },
    ".cm-selectionBackground, ::selection": {
      backgroundColor:
        "var(--accent-soft, rgba(224, 164, 88, 0.22)) !important",
    },
    ".cm-cursor": {
      borderLeftColor: "var(--accent, #e0a458)",
    },
    ".cm-panels": {
      backgroundColor: "var(--island-bg-strong, #1c1c1c)",
      color: "var(--text-secondary, #c4c4c4)",
      borderColor: "var(--island-border, #2a2a2a)",
    },
    ".cm-textfield": {
      backgroundColor: "var(--island-surface, #141414)",
      color: "var(--text-primary, #ececec)",
      border: "1px solid var(--island-border-strong, #333333)",
      borderRadius: "4px",
    },
    ".cm-button": {
      backgroundImage: "none",
      backgroundColor: "var(--island-elevated, #262626)",
      color: "var(--text-primary, #e0e0e0)",
      border: "1px solid var(--island-border-strong, #383838)",
      borderRadius: "4px",
    },
  },
  { dark: true },
);

export function CodeEditor({
  navigation,
  projectPath,
  memory,
  memoryKey,
  onPicture,
  gitVersion,
  newFile,
  agents,
  snippets,
  onOpen,
  path,
  text,
  error,
  dirty,
  jumpTo,
  onChange,
  onSave,
  onAsk,
  onRefresh,
  onEditor,
  onClose,
}: {
  navigation: Navigation;
  projectPath?: string;
  memory: Map<string, EditorMemory>;
  memoryKey: string;
  /** Shows the file as a picture instead (SVG). */
  onPicture?: () => void;
  gitVersion: number;
  newFile: boolean;
  agents: string[];
  snippets: string[];
  onOpen: (path: string) => void;
  path: string;
  text: string;
  error?: string;
  dirty: boolean;
  jumpTo?: { line: number; column?: number; matchLength?: number; seq: number };
  onChange: (next: string) => void;
  onSave: (content: string) => Promise<boolean | void>;
  /** Asks right away, or adds the text to the message being written. */
  onAsk: (text: string, mode: "send" | "insert") => void;
  onRefresh: () => void;
  onEditor: () => void;
  onClose: () => void;
}) {
  const host = useRef<HTMLDivElement>(null);
  const viewRef = useRef<EditorView | null>(null);
  const definition = useDefinitions(path, projectPath, navigation, viewRef);
  const [cursor, setCursor] = useState({ line: 1, col: 1 });
  const [selection, setSelection] = useState<{
    fromLine: number;
    toLine: number;
    text: string;
  } | null>(null);
  const [saving, setSaving] = useState(false);
  const [justSaved, setJustSaved] = useState(false);

  const lang = useMemo(() => fileLanguage(path), [path]);
  const [saved] = useState<EditorMemory>(
    () =>
      memory.get(memoryKey) ?? {
        anchor: 0,
        head: 0,
        scrollTop: 0,
        scrollLeft: 0,
        mode: "Code",
        previewTop: 0,
        accepted: [],
      },
  );
  const [mode, setMode] = useState<Mode>(saved.mode);
  const preview = mode === "Preview";
  const previewRef = useRef<HTMLElement>(null);
  const deferredText = useDeferredValue(text);
  const [wrap, setWrap] = useState(
    () => localStorage.getItem("levity.editor.wrap") === "true",
  );
  const wrapping = useMemo(() => new Compartment(), []);
  const gutter = useMemo(() => new Compartment(), []);
  const colors = useMemo(() => new Compartment(), []);
  const [base, setBase] = useState<string | null>(null);
  const [edit, setEdit] = useState<EditTarget>();
  const [accepted, setAccepted] = useState(saved.accepted);
  const activeSnippets = JSON.stringify(
    [...snippets, ...accepted].filter(Boolean).slice(-20),
  );
  const startEdit = () => {
    const v = viewRef.current;
    if (!v) return;
    const sel = v.state.selection.main;
    const { from, to } = sel.empty ? v.state.doc.lineAt(sel.head) : sel;
    setEdit({ from, to, source: v.state.sliceDoc(from, to) });
  };
  const [fontSize, setFontSize] = useState(readFontSize);

  useEffect(() => {
    localStorage.setItem(fontKey, String(fontSize));
    if (!preview) viewRef.current?.requestMeasure();
  }, [fontSize, mode]);
  useEffect(() => {
    let live = true;
    if (newFile) setBase("");
    else if (!error)
      void call<string>("editor_head", { path, projectPath }).then(
        (value) => {
          if (live) setBase(typeof value === "string" ? value : null);
        },
        () => {
          if (live) setBase(null);
        },
      );
    return () => {
      live = false;
    };
  }, [gitVersion, newFile, path, projectPath, error]);
  useEffect(() => {
    localStorage.setItem("levity.editor.wrap", String(wrap));
    viewRef.current?.dispatch({
      effects: wrapping.reconfigure(wrap ? EditorView.lineWrapping : []),
    });
  }, [wrap, error]);
  useEffect(() => {
    viewRef.current?.dispatch({
      effects: gutter.reconfigure(
        changeGutter(base, JSON.parse(activeSnippets)),
      ),
    });
  }, [base, activeSnippets, error]);
  useEffect(() => {
    const changed = new MutationObserver(() =>
      viewRef.current?.dispatch({
        effects: colors.reconfigure(syntaxColors()),
      }),
    );
    changed.observe(document.documentElement, {
      attributeFilter: ["data-theme"],
    });
    return () => changed.disconnect();
  }, [colors]);
  useLayoutEffect(() => {
    saved.mode = mode;
    saved.accepted = accepted;
    if (previewRef.current) previewRef.current.scrollTop = saved.previewTop;
  }, [mode, accepted]);
  const jumpLine = (line: number) => {
    setMode("Code");
    requestAnimationFrame(() => {
      const v = viewRef.current;
      if (!v) return;
      const anchor = v.state.doc.line(Math.min(line, v.state.doc.lines)).from;
      v.dispatch({
        selection: { anchor },
        effects: EditorView.scrollIntoView(anchor, { y: "center" }),
      });
      v.focus();
    });
  };

  const callbacks = useRef({ onChange, onSave, onAsk, path, onOpen });
  callbacks.current = { onChange, onSave, onAsk, path, onOpen };

  const openRelative = useCallback(
    (target: string) => callbacks.current.onOpen(target),
    [],
  );
  const triggerSave = async () => {
    const view = viewRef.current;
    if (!view || saving) return;
    setSaving(true);
    try {
      const saved = await callbacks.current.onSave(view.state.doc.toString());
      if (saved !== false) {
        setJustSaved(true);
        window.setTimeout(() => setJustSaved(false), 1500);
      }
    } finally {
      setSaving(false);
    }
  };

  const triggerAsk = (explain = false) => {
    const view = viewRef.current;
    if (!view) return;
    const sel = view.state.selection.main;
    const p = callbacks.current.path;
    if (!sel.empty) {
      const fromLine = view.state.doc.lineAt(sel.from).number;
      const toLine = view.state.doc.lineAt(sel.to).number;
      const snippet = view.state.sliceDoc(sel.from, sel.to);
      const range =
        fromLine === toLine ? `L${fromLine}` : `L${fromLine}-L${toLine}`;
      callbacks.current.onAsk(
        `${explain ? "Explain this selection, including its purpose and any pitfalls. " : ""}\`@${p}\` (${range}):\n\`\`\`\n${snippet}\n\`\`\`\n`,
        explain ? "send" : "insert",
      );
    } else {
      callbacks.current.onAsk(`@${p} `, "insert");
    }
  };

  useLayoutEffect(() => {
    if (error || !host.current) return;
    memory.set(memoryKey, saved);
    const state = EditorState.create({
      doc: text,
      extensions: [
        definition.extension,
        gutter.of([]),
        wrapping.of([]),
        lineNumbers(),
        indentationMarkers({
          colors: {
            dark: "var(--island-border-strong)",
            activeDark: "var(--text-muted)",
          },
        }),
        bracketColors,
        highlightActiveLineGutter(),
        highlightActiveLine(),
        history(),
        foldGutter(),
        drawSelection(),
        indentOnInput(),
        bracketMatching(),
        highlightSelectionMatches(),
        syntaxHighlighting(defaultHighlightStyle, { fallback: true }),
        lang?.name === "Shell" ? shellColors : [],
        colors.of(syntaxColors()),
        levityTheme,
        lang?.support ?? [],
        keymap.of([
          {
            key: "Mod-i",
            run: () => {
              startEdit();
              return true;
            },
          },
          {
            key: "Alt-z",
            run: () => {
              setWrap((w) => !w);
              return true;
            },
          },
          {
            key: "Mod-s",
            run: () => {
              void triggerSave();
              return true;
            },
          },
          {
            key: "Mod-l",
            run: () => {
              triggerAsk();
              return true;
            },
          },
          ...defaultKeymap,
          ...historyKeymap,
          ...searchKeymap,
          indentWithTab,
        ]),
        EditorView.updateListener.of((update) => {
          if (update.docChanged) {
            callbacks.current.onChange(update.state.doc.toString());
          }
          if (update.selectionSet || update.docChanged) {
            const sel = update.state.selection.main;
            const headLine = update.state.doc.lineAt(sel.head);
            setCursor({
              line: headLine.number,
              col: sel.head - headLine.from + 1,
            });
            if (!sel.empty) {
              setSelection({
                fromLine: update.state.doc.lineAt(sel.from).number,
                toLine: update.state.doc.lineAt(sel.to).number,
                text: update.state.sliceDoc(sel.from, sel.to),
              });
            } else {
              setSelection(null);
            }
          }
        }),
      ],
    });
    const view = new EditorView({ state, parent: host.current });
    viewRef.current = view;
    view.dispatch({
      selection: {
        anchor: Math.min(saved.anchor, state.doc.length),
        head: Math.min(saved.head, state.doc.length),
      },
    });
    view.scrollDOM.scrollTop = saved.scrollTop;
    view.scrollDOM.scrollLeft = saved.scrollLeft;
    // Load only the selected grammar, keeping edits and undo history intact.
    if (lang && !lang.support) {
      void lang.load().then(
        (support) => {
          if (viewRef.current === view)
            view.dispatch({ effects: StateEffect.appendConfig.of(support) });
        },
        (err) => console.warn("Unable to load syntax highlighting", err),
      );
    }
    return () => {
      const { anchor, head } = view.state.selection.main;
      Object.assign(saved, {
        anchor,
        head,
        scrollTop: view.scrollDOM.scrollTop,
        scrollLeft: view.scrollDOM.scrollLeft,
      });
      view.destroy();
      viewRef.current = null;
    };
  }, [path, error, lang]);

  // Sync external text updates (e.g., manual Reload) when document differs.
  useEffect(() => {
    const view = viewRef.current;
    if (!view || dirty) return;
    const current = view.state.doc.toString();
    if (current !== text) {
      view.dispatch({
        changes: { from: 0, to: current.length, insert: text },
      });
    }
  }, [text, dirty]);

  // Navigate to a requested line (e.g., clicking a match in SearchPanel).
  useEffect(() => {
    const view = viewRef.current;
    if (!view || !jumpTo || jumpTo.line < 1) return;
    if (saved.seq === jumpTo.seq) return;
    saved.seq = jumpTo.seq;
    setMode("Code");
    const lineNum = Math.min(Math.max(1, jumpTo.line), view.state.doc.lines);
    const lineInfo = view.state.doc.line(lineNum);
    view.focus();
    const anchor = Math.min(lineInfo.to, lineInfo.from + (jumpTo.column ?? 0));
    view.dispatch({
      selection: {
        anchor: Math.min(lineInfo.to, anchor + (jumpTo.matchLength ?? 0)),
        head: anchor,
      },
      effects: EditorView.scrollIntoView(anchor, { y: "center" }),
    });
    setCursor({ line: lineInfo.number, col: anchor - lineInfo.from + 1 });
  }, [jumpTo?.line, jumpTo?.column, jumpTo?.matchLength, jumpTo?.seq]);

  return (
    <div
      className="viewer editor-viewer"
      onKeyDownCapture={(event) => {
        const e = event.nativeEvent;
        const action = zoomAction(e, hasModifier(e));
        if (!action) return;
        event.preventDefault();
        event.stopPropagation();
        setFontSize((n) =>
          action === "reset"
            ? defaultSize
            : Math.max(
                minSize,
                Math.min(maxSize, n + (action === "out" ? -1 : 1)),
              ),
        );
      }}
    >
      <div className="viewer-bar">
        {!preview && definition.controls}
        <EditorNavigation
          path={path}
          projectPath={projectPath}
          onOpen={openRelative}
          view={() => viewRef.current}
          onJump={jumpLine}
        />
        {!!agents.length && (
          <span
            className="agent-attribution"
            title={"Touched by " + agents.join(", ")}
          >
            <Sparkles size={12} />
            {agents.length}
          </span>
        )}
        {dirty && (
          <span className="editor-dirty" title="Unsaved changes">
            ● Unsaved
          </span>
        )}
        {justSaved && !dirty && (
          <span className="editor-saved">
            <Check size={12} /> Saved
          </span>
        )}
        <span className="editor-meta">
          {lang?.name ??
            (path.match(/\.([^./]+)$/)?.[1].toUpperCase() || "Plain text")}
          {!preview && ` · Ln ${cursor.line}, Col ${cursor.col}`}
        </span>
        {lang?.name === "Markdown" && !error && (
          <div className="segmented" role="group" aria-label="Markdown view">
            {(["Code", "Split", "Preview"] as const).map((m) => (
              <button
                key={m}
                className={mode === m ? "on" : ""}
                aria-pressed={mode === m}
                onClick={() => {
                  setMode(m);
                  if (m !== "Preview")
                    requestAnimationFrame(() => viewRef.current?.focus());
                }}
              >
                {m}
              </button>
            ))}
          </div>
        )}
        {onPicture && (
          <button title="Show as picture" onClick={onPicture}>
            <ImageIcon size={14} />
          </button>
        )}
        <div
          className="segmented editor-size"
          role="group"
          aria-label="Editor font size"
        >
          <button
            title="Decrease font size"
            disabled={fontSize <= minSize}
            onClick={() => setFontSize(fontSize - 1)}
          >
            <Minus size={12} />
          </button>
          <button
            title="Reset font size"
            onClick={() => setFontSize(defaultSize)}
          >
            {fontSize}px
          </button>
          <button
            title="Increase font size"
            disabled={fontSize >= maxSize}
            onClick={() => setFontSize(fontSize + 1)}
          >
            <Plus size={12} />
          </button>
        </div>
        {!preview && (
          <button
            title={`Wrap lines (${shortcut("⌥Z")})`}
            aria-pressed={wrap}
            onClick={() => setWrap((w) => !w)}
          >
            <WrapText size={14} />
          </button>
        )}
        {!preview && (
          <button
            title={`Edit with AI (${shortcut("⌘I")})`}
            onClick={startEdit}
          >
            <WandSparkles size={14} />
          </button>
        )}
        {selection && !preview && (
          <button
            title="An agent explains the selected lines"
            onClick={() => triggerAsk(true)}
          >
            Explain
          </button>
        )}
        <button
          className="editor-ask-ai"
          aria-label="Add to chat"
          title={
            selection
              ? `Add lines ${selection.fromLine}–${selection.toLine} to your message (${shortcut("⌘L")})`
              : `Add this file to your message (${shortcut("⌘L")})`
          }
          onClick={() => triggerAsk()}
        >
          <Sparkles size={13} />
          {selection
            ? `Add L${selection.fromLine}${selection.toLine !== selection.fromLine ? `–${selection.toLine}` : ""} to chat`
            : "Add to chat"}
        </button>
        <button
          className={`editor-save ${dirty ? "active" : ""}`}
          disabled={!dirty || saving}
          aria-label="Save"
          title={`Save file (${shortcut("⌘S")})`}
          onClick={() => void triggerSave()}
        >
          <Save size={13} />
          Save
        </button>
        <button title="Refresh file" onClick={onRefresh}>
          <RefreshCw size={14} />
        </button>
        <button title="Open in external editor" onClick={onEditor}>
          <ArrowUpRight size={14} />
        </button>
        <button title="Close tab" onClick={onClose}>
          <X size={15} />
        </button>
      </div>
      {!preview && definition.panel}
      {error ? (
        <div className="viewer-message error">{error}</div>
      ) : (
        <>
          {edit && (
            <InlineEdit
              target={edit}
              path={path}
              projectPath={projectPath}
              onClose={() => setEdit(undefined)}
              onApply={(replacement) => {
                const v = viewRef.current;
                if (
                  !v ||
                  edit.to > v.state.doc.length ||
                  v.state.sliceDoc(edit.from, edit.to) !== edit.source
                )
                  return false;
                v.dispatch({
                  changes: {
                    from: edit.from,
                    to: edit.to,
                    insert: replacement,
                  },
                  selection: {
                    anchor:
                      edit.from + replacement.replace(/\r\n/g, "\n").length,
                  },
                  scrollIntoView: true,
                });
                setAccepted((prev) => [...prev, replacement].slice(-10));
                v.focus();
                return true;
              }}
            />
          )}
          <div
            className={mode === "Split" ? "editor-body split" : "editor-body"}
          >
            <div
              className="cm-host"
              hidden={preview}
              style={{ fontSize }}
              ref={host}
            />
            {mode !== "Code" && (
              <article
                className="editor-preview"
                aria-label="Markdown preview"
                style={{ fontSize }}
                tabIndex={0}
                ref={previewRef}
                onScroll={(e) => (saved.previewTop = e.currentTarget.scrollTop)}
              >
                <Suspense fallback="Loading preview…">
                  <MarkdownPreview
                    text={deferredText}
                    path={path}
                    projectPath={projectPath}
                    onOpen={openRelative}
                  />
                </Suspense>
              </article>
            )}
          </div>
        </>
      )}
    </div>
  );
}
