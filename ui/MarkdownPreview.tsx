import { memo, useEffect, useState, useMemo } from "react";
import Markdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import { openUrl } from "./chatApi";
import { call } from "./ipc";
import { Code, useHighlighter } from "./highlight";

function relative(path: string, href: string) {
  if (!href || /^(?:[a-z]+:|\/\/|#)/i.test(href)) return;
  try {
    const target = decodeURIComponent(href.split(/[?#]/)[0]).replaceAll(
      "\\",
      "/",
    );
    const parts = target.startsWith("/") ? [] : path.split("/").slice(0, -1);
    for (const part of target.split("/")) {
      if (!part || part === ".") continue;
      if (part === "..") {
        if (!parts.pop()) return;
      } else parts.push(part);
    }
    return parts.join("/");
  } catch {
    return;
  }
}
function LocalImage({
  path,
  projectPath,
  alt,
}: {
  path: string;
  projectPath?: string;
  alt: string;
}) {
  const [src, setSrc] = useState("");
  useEffect(() => {
    let live = true;
    setSrc("");
    call<string>("preview_image", { path, projectPath }).then(
      (data) => {
        if (live) setSrc(data);
      },
      () => {},
    );
    return () => {
      live = false;
    };
  }, [path, projectPath]);
  return src ? (
    <img loading="lazy" src={src} alt={alt} />
  ) : (
    <em title={path}>{alt || path}</em>
  );
}
let sequence = 0;
const Diagram = memo(function Diagram({ source }: { source: string }) {
  const [svg, setSvg] = useState("");
  useEffect(() => {
    let live = true;
    setSvg("");
    const timer = setTimeout(async () => {
      try {
        const [{ default: mermaid }, { default: purify }] = await Promise.all([
          import("mermaid"),
          import("dompurify"),
        ]);
        if (!live) return;
        mermaid.initialize({
          startOnLoad: false,
          securityLevel: "strict",
          theme: "dark",
          suppressErrorRendering: true,
        });
        const { svg } = await mermaid.render(
          "levityDiagram" + ++sequence,
          source,
        );
        if (live)
          setSvg(
            purify.sanitize(svg, {
              USE_PROFILES: { svg: true, svgFilters: true },
              FORBID_TAGS: ["foreignObject", "a"],
            }),
          );
      } catch {
        /* Incomplete diagrams remain readable as source while typing. */
      }
    }, 250);
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [source]);
  return svg ? (
    <img
      className="diagram"
      alt="Mermaid diagram"
      src={"data:image/svg+xml;charset=utf-8," + encodeURIComponent(svg)}
    />
  ) : (
    <code>{source}</code>
  );
});
export const MarkdownPreview = memo(function MarkdownPreview({
  text,
  path,
  projectPath,
  onOpen,
}: {
  text: string;
  path: string;
  projectPath?: string;
  onOpen: (path: string) => void;
}) {
  const hl = useHighlighter();
  const components = useMemo<Components>(
    () => ({
      a({ href = "", children }) {
        const target = relative(path, href);
        const external = /^(https?:|mailto:)/i.test(href);
        return target || external ? (
          <a
            href={href}
            onClick={(e) => {
              e.preventDefault();
              if (target) onOpen(target);
              else void openUrl(href).catch(() => {});
            }}
          >
            {children}
          </a>
        ) : (
          <span>{children}</span>
        );
      },
      img({ src, alt }) {
        const target =
          typeof src === "string" ? relative(path, src) : undefined;
        return target ? (
          <LocalImage path={target} projectPath={projectPath} alt={alt || ""} />
        ) : (
          <em>{alt || "Image"}</em>
        );
      },
      code({ className, children }) {
        const lang = className?.match(/language-(\S+)/)?.[1];
        const code = String(children).replace(/\n$/, "");
        if (lang === "mermaid") return <Diagram source={code} />;
        return lang ? (
          <Code code={code} lang={lang} hl={hl} />
        ) : (
          <code>{children}</code>
        );
      },
      pre: ({ children }) => (
        <div className="md-code">
          <pre>{children}</pre>
        </div>
      ),
      table: ({ children }) => (
        <div className="md-table">
          <table>{children}</table>
        </div>
      ),
    }),
    [path, projectPath, hl, onOpen],
  );
  return (
    <div className="md">
      <Markdown remarkPlugins={[remarkGfm]} components={components} skipHtml>
        {text}
      </Markdown>
    </div>
  );
});
