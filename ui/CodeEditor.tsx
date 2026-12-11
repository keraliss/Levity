import { useEffect, useMemo, useRef, useState } from "react";
import { EditorState, type Extension } from "@codemirror/state";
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
  bracketMatching,
  foldGutter,
  indentOnInput,
  syntaxHighlighting,
  defaultHighlightStyle,
} from "@codemirror/language";
import { searchKeymap, highlightSelectionMatches } from "@codemirror/search";
import { oneDark } from "@codemirror/theme-one-dark";
import { javascript } from "@codemirror/lang-javascript";
import { python } from "@codemirror/lang-python";
import { rust } from "@codemirror/lang-rust";
import { json } from "@codemirror/lang-json";
import { markdown } from "@codemirror/lang-markdown";
import { css } from "@codemirror/lang-css";
import { html } from "@codemirror/lang-html";
import {
  ArrowUpRight,
  Check,
  Code2,
  RefreshCw,
  Save,
  Sparkles,
  X,
} from "lucide-react";

function languageExtension(path: string): { label: string; ext: Extension[] } {
  const lower = path.toLowerCase();
  const name = lower.split(/[\\/]/).pop() ?? lower;
  const dot = name.lastIndexOf(".");
  const ext = dot >= 0 ? name.slice(dot + 1) : "";
  switch (ext) {
    case "ts":
      return { label: "TypeScript", ext: [javascript({ typescript: true })] };
    case "tsx":
      return {
        label: "TSX",
        ext: [javascript({ typescript: true, jsx: true })],
      };
    case "js":
    case "mjs":
    case "cjs":
      return { label: "JavaScript", ext: [javascript()] };
    case "jsx":
      return { label: "JSX", ext: [javascript({ jsx: true })] };
    case "rs":
      return { label: "Rust", ext: [rust()] };
    case "py":
      return { label: "Python", ext: [python()] };
    case "json":
      return { label: "JSON", ext: [json()] };
    case "md":
    case "markdown":
      return { label: "Markdown", ext: [markdown()] };
    case "css":
      return { label: "CSS", ext: [css()] };
    case "html":
    case "htm":
    case "svg":
      return { label: "HTML", ext: [html()] };
    default:
      return { label: ext ? ext.toUpperCase() : "Plain text", ext: [] };
  }
}

const levityTheme = EditorView.theme(
  {
    "&": {
      height: "100%",
      backgroundColor: "#151515",
      color: "var(--text-primary, #e0e0e0)",
      fontSize: "13px",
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
  path,
  text,
  error,
  dirty,
  jumpTo,
  onChange,
  onSave,
  onAskAi,
  onRefresh,
  onEditor,
  onClose,
}: {
  path: string;
  text: string;
  error?: string;
  dirty: boolean;
  jumpTo?: { line: number; seq: number };
  onChange: (next: string) => void;
  onSave: (content: string) => Promise<boolean | void>;
  onAskAi: (prompt: string) => void;
  onRefresh: () => void;
  onEditor: () => void;
  onClose: () => void;
}) {
  const host = useRef<HTMLDivElement>(null);
  const viewRef = useRef<EditorView | null>(null);
  const [cursor, setCursor] = useState({ line: 1, col: 1 });
  const [selection, setSelection] = useState<{
    fromLine: number;
    toLine: number;
    text: string;
  } | null>(null);
  const [saving, setSaving] = useState(false);
  const [justSaved, setJustSaved] = useState(false);

  const lang = useMemo(() => languageExtension(path), [path]);

  const callbacks = useRef({ onChange, onSave, onAskAi, path });
  callbacks.current = { onChange, onSave, onAskAi, path };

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

  const triggerAskAi = () => {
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
      callbacks.current.onAskAi(
        `Regarding \`@${p}\` (${range}):\n\`\`\`\n${snippet}\n\`\`\`\n`,
      );
    } else {
      callbacks.current.onAskAi(`Regarding \`@${p}\`: `);
    }
  };

  useEffect(() => {
    if (error || !host.current) return;
    const state = EditorState.create({
      doc: text,
      extensions: [
        lineNumbers(),
        highlightActiveLineGutter(),
        highlightActiveLine(),
        history(),
        foldGutter(),
        drawSelection(),
        indentOnInput(),
        bracketMatching(),
        highlightSelectionMatches(),
        syntaxHighlighting(defaultHighlightStyle, { fallback: true }),
        oneDark,
        levityTheme,
        ...lang.ext,
        keymap.of([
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
              triggerAskAi();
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
    return () => {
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

  // Navigate to a requested line (e.g., clicking a match in SearchModal).
  useEffect(() => {
    const view = viewRef.current;
    if (!view || !jumpTo || jumpTo.line < 1) return;
    const lineNum = Math.min(Math.max(1, jumpTo.line), view.state.doc.lines);
    const lineInfo = view.state.doc.line(lineNum);
    view.dispatch({
      selection: { anchor: lineInfo.from },
      effects: EditorView.scrollIntoView(lineInfo.from, { y: "center" }),
    });
    setCursor({ line: lineInfo.number, col: 1 });
    view.focus();
  }, [jumpTo?.line, jumpTo?.seq, text]);

  return (
    <div className="viewer editor-viewer">
      <div className="viewer-bar">
        <Code2 size={14} />
        <span className="editor-path" title={path}>
          {path}
        </span>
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
          {lang.label} · Ln {cursor.line}, Col {cursor.col}
        </span>
        <button
          className="editor-ask-ai"
          title={
            selection
              ? `Ask AI about lines ${selection.fromLine}–${selection.toLine} (⌘L)`
              : "Ask AI about this file (⌘L)"
          }
          onClick={triggerAskAi}
        >
          <Sparkles size={13} />
          {selection
            ? `Ask AI (L${selection.fromLine}${selection.toLine !== selection.fromLine ? `–${selection.toLine}` : ""})`
            : "Ask AI"}
        </button>
        <button
          className={`editor-save ${dirty ? "active" : ""}`}
          disabled={!dirty || saving}
          title="Save file (⌘S)"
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
      {error ? (
        <div className="viewer-message error">{error}</div>
      ) : (
        <div className="cm-host" ref={host} />
      )}
    </div>
  );
}
