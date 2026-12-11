import { useSyncExternalStore } from "react";

type Highlight = (code: string, lang: string) => string | null;
let impl: Highlight | null = null;
let loading: Promise<void> | null = null;
const watchers = new Set<() => void>();

function load() {
  loading ??= import("./hljs").then(
    (m) => {
      impl = m.highlight;
      watchers.forEach((w) => w());
    },
    () => {},
  );
  return loading;
}

/** The highlighter once its chunk has loaded (null until then). */
export function useHighlighter(): Highlight | null {
  return useSyncExternalStore(
    (cb) => {
      watchers.add(cb);
      void load();
      return () => watchers.delete(cb);
    },
    () => impl,
  );
}

const extensions: Record<string, string> = {
  ts: "typescript",
  tsx: "typescript",
  mts: "typescript",
  cts: "typescript",
  js: "javascript",
  jsx: "javascript",
  mjs: "javascript",
  cjs: "javascript",
  rs: "rust",
  py: "python",
  sh: "bash",
  bash: "bash",
  zsh: "bash",
  json: "json",
  css: "css",
  html: "xml",
  htm: "xml",
  xml: "xml",
  svg: "xml",
  md: "markdown",
  yml: "yaml",
  yaml: "yaml",
  toml: "ini",
  ini: "ini",
  go: "go",
  java: "java",
  c: "c",
  h: "c",
  cc: "cpp",
  cpp: "cpp",
  hpp: "cpp",
  sql: "sql",
  swift: "swift",
  diff: "diff",
  patch: "diff",
};

/** highlight.js language for a file path, by extension. */
export function languageOf(path: string) {
  const ext = path.split("/").pop()?.split(".").pop()?.toLowerCase() ?? "";
  return extensions[ext] ?? "";
}

/** A line or block of code, highlighted when possible. */
export function Code({
  code,
  lang,
  hl,
}: {
  code: string;
  lang: string;
  hl: Highlight | null;
}) {
  const html = hl && lang ? hl(code, lang) : null;
  return html === null ? (
    <code>{code}</code>
  ) : (
    <code className="hl" dangerouslySetInnerHTML={{ __html: html }} />
  );
}
