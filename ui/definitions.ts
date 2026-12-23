import {
  LanguageDescription,
  ensureSyntaxTree,
  syntaxTree,
} from "@codemirror/language";
import { languages } from "@codemirror/language-data";
import { Text, type EditorState } from "@codemirror/state";
import type { SyntaxNode, Tree } from "@lezer/common";
import { call } from "./ipc";
import type { SearchMatch } from "./SearchPanel";

export type Location = {
  path: string;
  line: number;
  column: number;
  matchLength: number;
};
export type Definition = Location & { preview: string };
export function fileLanguage(path: string) {
  const name = path.split(/[\\/]/).pop() ?? path;
  const lower = name.toLowerCase();
  if (
    /\.(zsh|bashrc|bash_profile|zshrc|zprofile|profile)$|^\.env(?:\.|$)/.test(
      lower,
    )
  )
    return LanguageDescription.matchLanguageName(languages, "Shell");
  if (lower === "cargo.lock")
    return LanguageDescription.matchLanguageName(languages, "TOML");
  return (
    LanguageDescription.matchFilename(languages, name) ??
    LanguageDescription.matchFilename(languages, lower)
  );
}

export function symbolAt(state: EditorState, pos: number) {
  const line = state.doc.lineAt(pos);
  for (const match of line.text.matchAll(
    /[\p{ID_Start}_$][\p{ID_Continue}$]*/gu,
  )) {
    const from = line.from + match.index;
    const to = from + match[0].length;
    if (from > pos) break;
    if (pos > to) continue;
    const shell = state
      .languageDataAt<{ line?: string }>("commentTokens", pos)
      .some((t) => t?.line === "#");
    const skip = shell && match[0].startsWith("$") ? 1 : 0;
    if (to <= from + skip) return;
    const node = syntaxTree(state).resolveInner(from + skip, 1);
    if (/Comment|^String$|LineComment|BlockComment/i.test(node.name)) return;
    return { from: from + skip, to, name: match[0].slice(skip) };
  }
}

const scopes =
  /^(Block|CompoundStatement|Body|ArrowFunction|ClosureExpression|Function(Item|Declaration|Expression|Definition|Decl)|Method(Declaration|Definition|Decl)|ForStatement|ForExpression|CatchClause|ConstructorDeclaration)$/;
const types = /^(StructItem|EnumItem|TraitItem|TypeItem|UnionItem)$/;
const declaration =
  /^(VariableDefinition|TypeDefinition|PropertyDefinition|BoundIdentifier|Definition|DefName)$/;
const namedFunction =
  /^(Function(Item|Declaration|Definition|Decl)|Method(Declaration|Definition|Decl)|ClassDefinition)$/;

function binding(node: SyntaxNode, doc: Text) {
  const parent = node.parent;
  if (!parent) return false;
  if (declaration.test(node.name)) return true;
  if (node.name === "TypeIdentifier")
    return (
      types.test(parent.name) &&
      parent.getChild("TypeIdentifier")?.from === node.from
    );
  if (node.name === "FieldIdentifier")
    return parent.name === "FieldDeclaration";
  if (node.name === "Identifier")
    return (
      /^(EnumVariant|FunctionDeclarator|InitDeclarator|ParameterDeclaration|Declaration)$/.test(
        parent.name,
      ) && parent.getChild("Identifier")?.from === node.from
    );
  if (node.name === "VariableName") {
    if (parent.name === "AssignStatement") return !node.prevSibling;
    if (parent.name === "ParamList")
      return ["(", ",", "*", "**"].includes(node.prevSibling?.name ?? "");
    return (
      /^(FunctionDefinition|ClassDefinition|ForStatement)$/.test(parent.name) &&
      parent.getChild("VariableName")?.from === node.from
    );
  }
  if (node.name === "variableName.definition")
    return doc.sliceString(node.to, node.to + 1) === "=";
  return false;
}

function collect(
  tree: Tree,
  doc: Text,
  path: string,
  name: string,
  at?: number,
) {
  const found: { distance: number; target: Definition; local: boolean }[] = [];
  const lang = fileLanguage(path)?.name;
  function add(from: number, scope: SyntaxNode | null, ordered: boolean) {
    const line = doc.lineAt(from);
    if (scope && (at === undefined || at < scope.from || at > scope.to)) return;
    if (ordered && at !== undefined && from > at) return;
    found.push({
      distance: scope ? scope.to - scope.from : Infinity,
      local: ordered,
      target: {
        path,
        line: line.number,
        column: from - line.from,
        matchLength: name.length,
        preview: line.text.trim().slice(0, 140),
      },
    });
  }
  // Local declarations must enclose the use. For other files, skip
  // function bodies so their private bindings never become jump targets.
  tree.iterate({
    enter(n) {
      if (
        scopes.test(n.name) &&
        !namedFunction.test(n.name) &&
        (at === undefined || at < n.from || at > n.to)
      )
        return false;
      if (
        n.name === "UseDeclaration" ||
        n.name === "ImportDeclaration" ||
        n.name === "ImportStatement"
      )
        return false;
      if (
        n.to - n.from !== name.length ||
        doc.sliceString(n.from, n.to) !== name
      )
        return;
      const node = n.node;
      if (!binding(node, doc)) return;
      let scope = node.parent;
      const hoisted = scope && namedFunction.test(scope.name);
      if (hoisted) scope = scope!.parent;
      while (scope && !scopes.test(scope.name)) scope = scope.parent;
      const ordered =
        !hoisted &&
        (/^(LetDeclaration|AssignStatement|VariableDeclaration|VarDecl|LocalVariableDeclaration)$/.test(
          node.parent?.name ?? "",
        ) ||
          lang === "Shell");
      if (
        lang === "Rust" &&
        node.parent?.name === "LetDeclaration" &&
        at !== undefined &&
        at > node.to &&
        at < node.parent.to
      )
        return;
      add(node.from, scope, ordered);
    },
  });
  // Stream modes don't expose function nodes. Match declarations only.
  if (
    lang === "Shell" ||
    !lang ||
    lang === "Properties files" ||
    lang === "TOML" ||
    lang === "YAML"
  ) {
    for (let i = 1; i <= doc.lines; i++) {
      const line = doc.line(i);
      const m = line.text.match(
        /^\s*(?:(?:local|export|declare|readonly|function)\s+)?([\w-]+)\s*(?:\(\s*\)|=|:|\{)/,
      );
      if (m?.[1] === name && !found.some((f) => f.target.line === i))
        add(line.from + line.text.indexOf(name), null, /=/.test(line.text));
    }
  }
  found.sort(
    (a, b) =>
      a.distance - b.distance ||
      b.target.line - a.target.line ||
      b.target.column - a.target.column,
  );
  if (at !== undefined && found[0]?.local) return [found[0].target];
  return found
    .filter((f) => f.distance === found[0].distance)
    .map((f) => f.target);
}

function family(path: string) {
  const lang = fileLanguage(path)?.name;
  if (lang && ["JavaScript", "TypeScript", "JSX", "TSX"].includes(lang))
    return "js";
  if (lang === "C" || lang === "C++") return "cpp";
  return lang ?? path.split(".").pop();
}

function imported(doc: Text, path: string, symbol: string) {
  const rust = path.endsWith(".rs");
  for (let i = 1; i <= doc.lines; i++) {
    const text = doc.line(i).text;
    if (rust) {
      const use = text.match(
        /^\s*(?:pub\s+)?use\s+([\w:]+)::(?:\{(.+)\}|([^;]+));/,
      );
      if (!use) continue;
      for (const part of (use[2] ?? use[3]).split(",")) {
        const [original, alias] = part.trim().split(/\s+as\s+/);
        if ((alias ?? original) === symbol)
          return {
            name: original,
            module: use[1]
              .replace(/^(crate|self|super)::/, "")
              .replaceAll("::", "/"),
          };
      }
      continue;
    }
    const match =
      text.match(/^\s*import\s+(?:type\s+)?(.+?)\s+from\s+['"]([^'"]+)/) ??
      text.match(/^\s*from\s+(\S+)\s+import\s+(.+)/);
    if (!match) continue;
    const python = text.trimStart().startsWith("from ");
    const names = match[python ? 2 : 1];
    for (const entry of names.replace(/[{}()]/g, "").split(",")) {
      const [original, alias] = entry
        .trim()
        .replace(/^type\s+/, "")
        .split(/\s+as\s+/);
      if ((alias ?? original) !== symbol) continue;
      const source = match[python ? 1 : 2];
      const dirs = path.split("/").slice(0, -1);
      if (python)
        return {
          name: original,
          module: source.replace(/^\.+/, "").replaceAll(".", "/"),
        };
      if (!source.startsWith(".")) return { name: original };
      for (const part of source.split("/")) {
        if (part === "..") dirs.pop();
        else if (part !== ".") dirs.push(part);
      }
      return {
        name: original,
        module: dirs.join("/").replace(/\.[cm]?[jt]sx?$/, ""),
      };
    }
  }
}

// Yield during long parses so typing and cancelling remain responsive.
async function parseFile(path: string, text: string, signal: AbortSignal) {
  const support = await fileLanguage(path)?.load();
  if (!support) return;
  const parser = support.language.parser.startParse(text);
  let start = performance.now();
  while (!signal.aborted) {
    const tree = parser.advance();
    if (tree) return tree;
    if (performance.now() - start > 12) {
      await new Promise((resolve) => setTimeout(resolve, 0));
      start = performance.now();
    }
  }
}

export async function definitions(
  state: EditorState,
  path: string,
  projectPath: string | undefined,
  from: number,
  symbol: string,
  drafts: Map<string, string>,
  signal: AbortSignal,
) {
  const tree =
    (fileLanguage(path)?.support
      ? ensureSyntaxTree(state, state.doc.length, 20)
      : null) ??
    (await parseFile(path, state.doc.toString(), signal)) ??
    syntaxTree(state);
  if (signal.aborted) return [];
  const local = collect(tree, state.doc, path, symbol, from);
  if (local.length) return local;
  const imp = imported(state.doc, path, symbol);
  const name = imp?.name ?? symbol;
  const kind = family(path);
  const results = await call<{ matches: SearchMatch[]; truncated: boolean }>(
    "search_files",
    {
      query: name,
      exact: true,
      projectPath,
      maxResults: 5000,
      definitionLookup: true,
    },
  );
  const paths = new Set(drafts.keys());
  const likely = new Set<string>();
  for (const match of results.matches) {
    paths.add(match.path);
    if (
      /\b(fn|function|func|const|def|class|static|pub|struct|enum|trait|type|interface|export|let|var)\b|^\s*[\w$]+\s*=/.test(
        match.text,
      )
    )
      likely.add(match.path);
  }
  const candidates = [...paths].filter((p) => p !== path && family(p) === kind);
  const matchesModule = (p: string) => {
    const stem = p
      .replace(/\.[^.]+$/, "")
      .replace(/\/(index|mod|__init__)$/, "");
    if (!imp?.module) return false;
    return kind === "js"
      ? stem === imp.module
      : ("/" + stem).endsWith("/" + imp.module);
  };
  const rank = (p: string) =>
    matchesModule(p) ? 3 : drafts.has(p) ? 2 : likely.has(p) ? 1 : 0;
  candidates.sort((a, b) => rank(b) - rank(a));
  // Bound I/O for common names that occur in thousands of files.
  const found: Definition[] = [];
  for (const p of candidates.slice(0, 60)) {
    if (signal.aborted) return [];
    if (found.some((d) => matchesModule(d.path)) && !matchesModule(p)) break;
    try {
      const text =
        drafts.get(p) ??
        (await call<string>("read_file", { path: p, projectPath }));
      if (signal.aborted) return [];
      if (!text.includes(name)) continue;
      const doc = Text.of(text.split(/\r?\n/));
      const tree = await parseFile(p, doc.toString(), signal);
      if (tree) found.push(...collect(tree, doc, p, name));
    } catch {
      /* A file can disappear between project search and reading it. */
    }
  }
  return found;
}
