import { type Range, StateField, Text } from "@codemirror/state";
import { Chunk } from "@codemirror/merge";
import { syntaxTree } from "@codemirror/language";
import {
  Decoration,
  EditorView,
  GutterMarker,
  gutter,
  ViewPlugin,
  type ViewUpdate,
} from "@codemirror/view";

const colors = ["#e8b966", "#c78aee", "#55bed5", "#8fc789"].map((color) =>
  Decoration.mark({ attributes: { style: `color:${color}` } }),
);
function brackets(view: EditorView) {
  const marks: Range<Decoration>[] = [];
  const tree = syntaxTree(view.state);
  for (const { from, to } of view.visibleRanges) {
    let depth = 0;
    tree.iterate({
      from,
      to,
      enter(n) {
        if (n.to - n.from === 1 && /^[(){}\[\]]$/.test(n.name))
          marks.push(colors[depth % colors.length].range(n.from, n.to));
        depth++;
      },
      leave() {
        depth--;
      },
    });
  }
  return Decoration.set(marks, true);
}
export const bracketColors = ViewPlugin.fromClass(
  class {
    decorations;
    constructor(view: EditorView) {
      this.decorations = brackets(view);
    }
    update(u: ViewUpdate) {
      if (
        u.docChanged ||
        u.viewportChanged ||
        syntaxTree(u.startState) !== syntaxTree(u.state)
      )
        this.decorations = brackets(u.view);
    }
  },
  { decorations: (p) => p.decorations },
);

class ChangeMark extends GutterMarker {
  constructor(readonly kind: string) {
    super();
  }
  toDOM() {
    const el = document.createElement("span");
    el.className = "change-mark " + this.kind;
    el.title =
      this.kind === "agent"
        ? "Matches an agent edit"
        : this.kind + " since HEAD";
    return el;
  }
}
const added = new ChangeMark("added"),
  removed = new ChangeMark("deleted"),
  modified = new ChangeMark("modified"),
  agent = new ChangeMark("agent");

export function changeGutter(base: string | null, snippets: string[]) {
  const original = Text.of((base ?? "").split(/\r?\n/));
  const config = { timeout: 40 };
  const changes = StateField.define<readonly Chunk[]>({
    create: (s) => (base === null ? [] : Chunk.build(original, s.doc, config)),
    update: (chunks, tr) =>
      tr.docChanged && base !== null
        ? Chunk.updateB(chunks, original, tr.newDoc, tr.changes, config)
        : chunks,
  });
  const matches = StateField.define<Set<number>>({
    create: (s) => findAgentLines(s.doc),
    update: (lines, tr) => (tr.docChanged ? findAgentLines(tr.newDoc) : lines),
  });
  function findAgentLines(doc: Text) {
    const lines = new Set<number>();
    if (!snippets.length) return lines;
    const text = doc.toString();
    for (const snippet of snippets) {
      const pos = text.indexOf(snippet);
      if (pos < 0 || pos !== text.lastIndexOf(snippet)) continue;
      const end = doc.lineAt(pos + snippet.length - 1).number;
      for (let i = doc.lineAt(pos).number; i <= end; i++) lines.add(i);
    }
    return lines;
  }
  return [
    changes,
    matches,
    gutter({
      class: "editor-changes",
      lineMarker(view, line) {
        const state = view.state;
        const chunks = state.field(changes);
        let low = 0,
          high = chunks.length;
        while (low < high) {
          const mid = (low + high) >> 1;
          if (chunks[mid].fromB <= line.from) low = mid + 1;
          else high = mid;
        }
        const c = chunks[low - 1];
        if (!c || (line.from >= c.toB && line.from !== c.fromB)) {
          const next = chunks[low];
          return next &&
            next.fromB > state.doc.length &&
            line.to === state.doc.length
            ? removed
            : null;
        }
        if (c.fromB === c.toB) return removed;
        return c.fromA === c.toA ? added : modified;
      },
      lineMarkerChange: (u) => u.docChanged,
    }),
    gutter({
      class: "editor-agent-lines",
      lineMarker: (v, l) =>
        v.state.field(matches).has(v.state.doc.lineAt(l.from).number)
          ? agent
          : null,
      lineMarkerChange: (u) => u.docChanged,
    }),
  ];
}
