import { useEffect, useRef, useState } from "react";
import { Decoration, EditorView, keymap } from "@codemirror/view";
import { StateEffect, StateField } from "@codemirror/state";
import { ArrowLeft, LocateFixed, X } from "lucide-react";
import {
  definitions,
  symbolAt,
  type Definition,
  type Location,
} from "./definitions";
import { isMac } from "./keys";

const underline = StateEffect.define<{ from: number; to: number } | null>();
const link = Decoration.mark({ class: "definition-link" });
const hover = StateField.define({
  create: () => Decoration.none,
  update(value, tr) {
    for (const e of tr.effects)
      if (e.is(underline))
        return e.value
          ? Decoration.set(link.range(e.value.from, e.value.to))
          : Decoration.none;
    return tr.docChanged || tr.selection ? Decoration.none : value;
  },
  provide: (f) => EditorView.decorations.from(f),
});
function clear(view: EditorView) {
  if (view.state.field(hover).size)
    view.dispatch({ effects: underline.of(null) });
}
function hit(view: EditorView, e: MouseEvent) {
  if (
    !(e.ctrlKey || e.metaKey) ||
    e.altKey ||
    e.shiftKey ||
    !view.contentDOM.contains(e.target as Node)
  )
    return;
  const pos = view.posAtCoords({ x: e.clientX, y: e.clientY });
  return pos === null ? undefined : symbolAt(view.state, pos);
}

export type Navigation = {
  drafts: () => Map<string, string>;
  jump: (origin: Location, target: Location) => void;
  back?: () => void;
};
type Lookup = {
  origin: Location;
  items: Definition[];
  message: string;
};
export function useDefinitions(
  path: string,
  projectPath: string | undefined,
  nav: Navigation,
  viewRef: React.RefObject<EditorView | null>,
) {
  const [lookup, setLookup] = useState<Lookup>();
  const request = useRef<AbortController | null>(null);
  const dismiss = () => {
    request.current?.abort();
    setLookup(undefined);
  };
  const navigate = (origin: Location, target: Location) => {
    dismiss();
    nav.jump(origin, target);
  };
  const go = async (view: EditorView, pos: number) => {
    dismiss();
    const { state } = view;
    const word = symbolAt(state, pos);
    const line = state.doc.lineAt(pos);
    const origin = {
      path,
      line: line.number,
      column: pos - line.from,
      matchLength: 0,
    };
    const current = { origin, items: [] };
    if (!word) {
      setLookup({ ...current, message: "Place the cursor on a symbol." });
      return;
    }
    const controller = new AbortController();
    request.current = controller;
    const active = () =>
      !controller.signal.aborted &&
      viewRef.current === view &&
      view.state.doc === state.doc;
    setLookup({ ...current, message: "Looking for " + word.name + "…" });
    try {
      const targets = await definitions(
        state,
        path,
        projectPath,
        word.from,
        word.name,
        nav.drafts(),
        controller.signal,
      );
      if (!active()) return;
      if (targets.length === 1) navigate(origin, targets[0]);
      else
        setLookup({
          ...current,
          items: targets,
          message: targets.length
            ? "Definitions of " + word.name
            : "No definition found for " + word.name,
        });
    } catch (e) {
      if (active())
        setLookup({
          ...current,
          message: "Definition lookup failed. " + String(e),
        });
    }
  };
  const handlers = useRef({ go, dismiss, back: nav.back });
  handlers.current = { go, dismiss, back: nav.back };
  useEffect(() => () => request.current?.abort(), []);
  useEffect(() => {
    if (!lookup) return;
    const escape = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        dismiss();
      }
    };
    document.addEventListener("keydown", escape, true);
    const timer =
      !lookup.items.length && !lookup.message.endsWith("…")
        ? setTimeout(dismiss, 3500)
        : undefined;
    return () => {
      document.removeEventListener("keydown", escape, true);
      clearTimeout(timer);
    };
  }, [lookup]);
  const extension = [
    hover,
    EditorView.domEventHandlers({
      mousemove(e, v) {
        const word = hit(v, e);
        if (!word) {
          clear(v);
          return false;
        }
        const prev = v.state.field(hover).iter();
        if (prev.from !== word.from || prev.to !== word.to)
          v.dispatch({ effects: underline.of(word) });
        return false;
      },
      mouseleave(_, v) {
        clear(v);
      },
      keyup(e, v) {
        if (!e.metaKey && !e.ctrlKey) clear(v);
      },
      blur(_, v) {
        clear(v);
      },
      contextmenu(e, v) {
        if (e.ctrlKey && hit(v, e)) {
          e.preventDefault();
          return true;
        }
        return false;
      },
      mousedown(e, v) {
        const word = hit(v, e);
        if (!word || (e.button !== 0 && !(e.button === 2 && e.ctrlKey)))
          return false;
        e.preventDefault();
        // Suppress native multi-selection. Wait for release before changing
        // files so the same mouse gesture can't move the destination caret.
        return true;
      },
      mouseup(e, v) {
        const word = hit(v, e);
        if (!word || (e.button !== 0 && !(e.button === 2 && e.ctrlKey)))
          return false;
        e.preventDefault();
        clear(v);
        v.focus();
        void handlers.current.go(v, word.from);
        return true;
      },
    }),
    EditorView.updateListener.of((update) => {
      if (update.docChanged || update.selectionSet) handlers.current.dismiss();
    }),
    keymap.of([
      {
        key: "F12",
        run: (v) => {
          void handlers.current.go(v, v.state.selection.main.head);
          return true;
        },
      },
      {
        key: isMac ? "Ctrl--" : "Alt-ArrowLeft",
        run: () => {
          const back = handlers.current.back;
          if (!back) return false;
          back();
          return true;
        },
      },
    ]),
  ];
  const controls = (
    <>
      {nav.back && (
        <button
          title={isMac ? "Go back (⌃−)" : "Go back (Alt+Left)"}
          onClick={nav.back}
        >
          <ArrowLeft size={14} />
        </button>
      )}
      <button
        title={`Go to definition (F12${isMac ? ", ⌘-click" : ""} or Ctrl-click)`}
        onClick={() => {
          const v = viewRef.current;
          if (v) void go(v, v.state.selection.main.head);
        }}
      >
        <LocateFixed size={14} />
      </button>
    </>
  );
  const panel = lookup && (
    <div className="definition-results">
      <div role="status">
        {lookup.message}
        <button title="Dismiss definitions" onClick={dismiss}>
          <X size={13} />
        </button>
      </div>
      {lookup.items.map((item) => (
        <button
          key={item.path + ":" + item.line + ":" + item.column}
          onClick={() => navigate(lookup.origin, item)}
        >
          <strong>
            {item.path} · {item.line}
          </strong>
          <code>{item.preview}</code>
        </button>
      ))}
    </div>
  );
  return { extension, controls, panel };
}
