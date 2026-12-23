import { memo, useState, type ReactNode } from "react";
import { Check, Copy } from "lucide-react";
import { openUrl } from "../chatApi";
import { Code, useHighlighter } from "../highlight";

/** Small, safe markdown renderer: builds React elements only, never raw HTML. */

export async function copyText(text: string) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    try {
      const area = document.createElement("textarea");
      area.value = text;
      area.style.position = "fixed";
      area.style.opacity = "0";
      document.body.appendChild(area);
      area.select();
      const ok = document.execCommand("copy");
      area.remove();
      return ok;
    } catch {
      return false;
    }
  }
}

export function CopyButton({
  text,
  label = "Copy",
}: {
  text: string;
  label?: string;
}) {
  const [done, setDone] = useState(false);
  return (
    <button
      className="copy-button"
      title={label}
      aria-label={label}
      onClick={async () => {
        if (await copyText(text)) {
          setDone(true);
          setTimeout(() => setDone(false), 1400);
        }
      }}
    >
      {done ? <Check size={12} /> : <Copy size={12} />}
      {done ? "Copied" : label === "Copy" ? "Copy" : ""}
    </button>
  );
}

const inlinePattern =
  /(`+)([\s\S]*?[^`])\1(?!`)|\*\*([^\n]+?)\*\*|__([^\n]+?)__|~~([^\n]+?)~~|\*([^\s*][^*\n]*?)\*|(?<![\w])_([^\s_][^_\n]*?)_(?![\w])|\[([^\]\n]+)\]\(([^)\s]+)\)|(https?:\/\/[^\s<>)\]]+[^\s<>)\].,;:!?'"])/g;

function safeUrl(url: string) {
  return /^(https?:|mailto:)/i.test(url) ? url : null;
}

/** Links open in the system browser, never inside the app's webview. */
function Link({ href, children }: { href: string; children: ReactNode }) {
  return (
    <a
      href={href}
      title={href}
      onClick={(e) => {
        e.preventDefault();
        void openUrl(href).catch(() => {});
      }}
    >
      {children}
    </a>
  );
}

function inline(text: string, key = ""): ReactNode[] {
  const out: ReactNode[] = [];
  let last = 0;
  let n = 0;
  for (const m of text.matchAll(inlinePattern)) {
    const at = m.index ?? 0;
    if (at > last) out.push(text.slice(last, at));
    const k = `${key}${n++}`;
    if (m[2] !== undefined)
      out.push(
        <code className="md-inline-code" key={k}>
          {m[2].trim()}
        </code>,
      );
    else if (m[3] !== undefined)
      out.push(<strong key={k}>{inline(m[3], k + ".")}</strong>);
    else if (m[4] !== undefined)
      out.push(<strong key={k}>{inline(m[4], k + ".")}</strong>);
    else if (m[5] !== undefined)
      out.push(<del key={k}>{inline(m[5], k + ".")}</del>);
    else if (m[6] !== undefined)
      out.push(<em key={k}>{inline(m[6], k + ".")}</em>);
    else if (m[7] !== undefined)
      out.push(<em key={k}>{inline(m[7], k + ".")}</em>);
    else if (m[8] !== undefined) {
      const href = safeUrl(m[9]);
      out.push(
        href ? (
          <Link key={k} href={href}>
            {inline(m[8], k + ".")}
          </Link>
        ) : (
          m[0]
        ),
      );
    } else if (m[10] !== undefined)
      out.push(
        <Link key={k} href={m[10]}>
          {m[10]}
        </Link>,
      );
    last = at + m[0].length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

function lines(text: string, key: string): ReactNode[] {
  const parts = text.split("\n");
  return parts.flatMap((part, i) => [
    ...(i ? [<br key={`${key}b${i}`} />] : []),
    ...inline(part, `${key}l${i}.`),
  ]);
}

function CodeBlock({ lang, code }: { lang: string; code: string }) {
  const hl = useHighlighter();
  return (
    <div className="md-code">
      <div className="md-code-head">
        <span>{lang || "text"}</span>
        <CopyButton text={code} />
      </div>
      <pre>
        <Code code={code} lang={lang.toLowerCase()} hl={hl} />
      </pre>
    </div>
  );
}

const fence = /^\s*(`{3,}|~{3,})\s*([\w+#.-]*)[^\n]*$/;
const heading = /^(#{1,6})\s+(.*?)\s*#*\s*$/;
const bullet = /^(\s*)([-*+])\s+(.*)$/;
const ordered = /^(\s*)(\d+)[.)]\s+(.*)$/;
const rule = /^\s*([-*_])(\s*\1){2,}\s*$/;
const tableSep = /^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$/;

const cells = (row: string) =>
  row
    .trim()
    .replace(/^\|/, "")
    .replace(/\|$/, "")
    .split("|")
    .map((c) => c.trim());

function blocks(src: string, base = ""): ReactNode[] {
  const rows = src.replace(/\r\n?/g, "\n").split("\n");
  const out: ReactNode[] = [];
  let i = 0;
  let n = 0;
  const key = () => `${base}b${n++}`;
  const startsBlock = (line: string, next?: string) =>
    fence.test(line) ||
    heading.test(line) ||
    bullet.test(line) ||
    ordered.test(line) ||
    rule.test(line) ||
    /^\s*>/.test(line) ||
    (line.includes("|") && next !== undefined && tableSep.test(next));
  while (i < rows.length) {
    const line = rows[i];
    if (!line.trim()) {
      i++;
      continue;
    }
    const f = line.match(fence);
    if (f) {
      const body: string[] = [];
      i++;
      while (
        i < rows.length &&
        !new RegExp(`^\\s*${f[1][0]}{${f[1].length},}\\s*$`).test(rows[i])
      )
        body.push(rows[i++]);
      i++;
      out.push(<CodeBlock key={key()} lang={f[2]} code={body.join("\n")} />);
      continue;
    }
    const h = line.match(heading);
    if (h) {
      const Tag = `h${Math.min(h[1].length + 1, 6)}` as "h2";
      const k = key();
      out.push(<Tag key={k}>{inline(h[2], k)}</Tag>);
      i++;
      continue;
    }
    if (rule.test(line)) {
      out.push(<hr key={key()} />);
      i++;
      continue;
    }
    if (/^\s*>/.test(line)) {
      const body: string[] = [];
      while (i < rows.length && /^\s*>/.test(rows[i]))
        body.push(rows[i++].replace(/^\s*>\s?/, ""));
      const k = key();
      out.push(<blockquote key={k}>{blocks(body.join("\n"), k)}</blockquote>);
      continue;
    }
    if (
      line.includes("|") &&
      i + 1 < rows.length &&
      tableSep.test(rows[i + 1])
    ) {
      const head = cells(line);
      const align = cells(rows[i + 1]).map((c) =>
        c.startsWith(":") && c.endsWith(":")
          ? "center"
          : c.endsWith(":")
            ? "right"
            : undefined,
      );
      i += 2;
      const body: string[][] = [];
      while (i < rows.length && rows[i].trim() && rows[i].includes("|"))
        body.push(cells(rows[i++]));
      const k = key();
      out.push(
        <div className="md-table" key={k}>
          <table>
            <thead>
              <tr>
                {head.map((c, ci) => (
                  <th key={ci} style={{ textAlign: align[ci] }}>
                    {inline(c, `${k}h${ci}`)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {body.map((r, ri) => (
                <tr key={ri}>
                  {head.map((_, ci) => (
                    <td key={ci} style={{ textAlign: align[ci] }}>
                      {inline(r[ci] ?? "", `${k}r${ri}c${ci}`)}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>,
      );
      continue;
    }
    if (bullet.test(line) || ordered.test(line)) {
      const k = key();
      const [node, next] = list(rows, i, k);
      out.push(node);
      i = next;
      continue;
    }
    const para: string[] = [line];
    i++;
    while (
      i < rows.length &&
      rows[i].trim() &&
      !startsBlock(rows[i], rows[i + 1])
    )
      para.push(rows[i++]);
    const k = key();
    out.push(<p key={k}>{lines(para.join("\n"), k)}</p>);
  }
  return out;
}

function list(rows: string[], start: number, key: string): [ReactNode, number] {
  const first = rows[start].match(bullet) || rows[start].match(ordered)!;
  const isOrdered = !!rows[start].match(ordered) && !rows[start].match(bullet);
  const indent = first[1].length;
  const items: ReactNode[] = [];
  let i = start;
  while (i < rows.length) {
    const m = rows[i].match(bullet) || rows[i].match(ordered);
    if (!m || m[1].length !== indent) break;
    const ik = `${key}i${items.length}`;
    const children: ReactNode[] = [];
    const text = [m[3]];
    i++;
    while (i < rows.length && rows[i].trim()) {
      const sub = rows[i].match(bullet) || rows[i].match(ordered);
      if (sub && sub[1].length > indent) {
        const [node, next] = list(rows, i, `${ik}n${children.length}`);
        children.push(node);
        i = next;
      } else if (sub) break;
      else if (/^\s+\S/.test(rows[i]) && !children.length)
        text.push(rows[i++].trim());
      else break;
    }
    items.push(
      <li key={ik}>
        {lines(text.join("\n"), ik)}
        {children}
      </li>,
    );
  }
  const Tag = isOrdered ? "ol" : "ul";
  return [
    <Tag
      key={key}
      start={isOrdered ? Number(first[2]) || undefined : undefined}
    >
      {items}
    </Tag>,
    i,
  ];
}

/** Splits at blank lines outside code fences, where no block can continue. */
export function chunks(text: string): string[] {
  const out: string[] = [];
  let current: string[] = [];
  let closing: RegExp | null = null;
  for (const line of text.replace(/\r\n?/g, "\n").split("\n")) {
    if (closing) {
      if (closing.test(line)) closing = null;
    } else {
      const open = line.match(fence);
      if (open)
        closing = new RegExp(`^\\s*${open[1][0]}{${open[1].length},}\\s*$`);
      else if (!line.trim()) {
        if (current.length) out.push(current.join("\n"));
        current = [];
        continue;
      }
    }
    current.push(line);
  }
  if (current.length) out.push(current.join("\n"));
  return out;
}

const Chunk = memo(function Chunk({ text }: { text: string }) {
  return <>{blocks(text)}</>;
});

/** While an answer streams only its last chunk changes, so only that one is
 * parsed and highlighted again. */
export const Markdown = memo(function Markdown({ text }: { text: string }) {
  return (
    <div className="md">
      {chunks(text).map((c, i) => (
        <Chunk key={i} text={c} />
      ))}
    </div>
  );
});
