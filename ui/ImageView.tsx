import { useEffect, useState } from "react";
import {
  ArrowUpRight,
  Code2,
  Image as ImageIcon,
  Minus,
  Plus,
  RefreshCw,
  X,
} from "lucide-react";
import { call } from "./ipc";

const SMALLEST = 1 / 8;
const LARGEST = 16;

export const isImage = (path: string) =>
  /\.(png|jpe?g|gif|webp|svg|avif|bmp|ico|tiff?|heic|heif)$/i.test(path);
/** Pictures that are text as well, so they can also be edited. */
export const isTextImage = (path: string) => /\.svg$/i.test(path);

type Loaded = { src: string; width: number; height: number };

/** A picture from the project. `version` changes when the file changed on disk. */
export function Picture({
  path,
  projectPath,
  version = 0,
  zoom = null,
  failure,
  onClick,
  onLoaded,
}: {
  path: string;
  projectPath?: string;
  version?: number;
  /** `null` fits the picture into the view. */
  zoom?: number | null;
  /** Shown instead of the error, where a missing picture is nothing unusual. */
  failure?: string;
  onClick?: () => void;
  onLoaded?: (picture: Loaded) => void;
}) {
  const [src, setSrc] = useState("");
  const [width, setWidth] = useState(0);
  const [error, setError] = useState("");
  useEffect(() => {
    let live = true;
    // The old picture stays until the new one is there.
    call<string>("preview_image", { path, projectPath }).then(
      (data) => {
        if (!live) return;
        setError("");
        setSrc(data);
      },
      (e) => {
        if (live) setError(String(e instanceof Error ? e.message : e));
      },
    );
    return () => {
      live = false;
    };
  }, [path, projectPath, version]);
  if (error)
    return (
      <div className={`viewer-message ${failure ? "" : "error"}`}>
        {failure ?? error}
      </div>
    );
  if (!src) return <div className="viewer-message">Loading picture…</div>;
  return (
    <img
      className={`picture ${zoom === null ? "fit" : ""} ${zoom && zoom > 1 ? "pixels" : ""}`}
      src={src}
      alt={path}
      draggable={false}
      style={zoom === null || !width ? undefined : { width: width * zoom }}
      onClick={onClick}
      onLoad={(e) => {
        const { naturalWidth, naturalHeight } = e.currentTarget;
        setWidth(naturalWidth);
        onLoaded?.({ src, width: naturalWidth, height: naturalHeight });
      }}
      onError={() =>
        setError(
          "This picture cannot be shown here. Open it in another app with the arrow button.",
        )
      }
    />
  );
}

const fileSize = (src: string) => {
  const bytes = ((src.length - src.indexOf(",") - 1) * 3) / 4;
  return bytes < 1_000_000
    ? `${Math.max(1, Math.round(bytes / 1000))} KB`
    : `${(bytes / 1_000_000).toFixed(1)} MB`;
};

export function ImageView({
  path,
  projectPath,
  version,
  onSource,
  onRefresh,
  onEditor,
  onClose,
}: {
  path: string;
  projectPath?: string;
  version?: number;
  /** Shows the file as text; only for pictures that are text. */
  onSource?: () => void;
  onRefresh: () => void;
  onEditor: () => void;
  onClose: () => void;
}) {
  const [zoom, setZoom] = useState<number | null>(null);
  const [picture, setPicture] = useState<Loaded>();
  const step = (factor: number) =>
    setZoom((z) => Math.min(LARGEST, Math.max(SMALLEST, (z ?? 1) * factor)));
  const toggle = () => setZoom((z) => (z === null ? 1 : null));
  return (
    <div className="viewer image-viewer">
      <div className="viewer-bar diff-bar">
        <ImageIcon size={14} />
        <span className="diff-path" title={path}>
          {path}
        </span>
        {picture && (
          <span className="image-meta">
            {picture.width > 0 && `${picture.width} × ${picture.height} · `}
            {fileSize(picture.src)}
          </span>
        )}
        <span className="diff-bar-spacer" />
        <div className="segmented" role="group" aria-label="Zoom">
          <button
            title="Zoom out"
            disabled={zoom !== null && zoom <= SMALLEST}
            onClick={() => step(1 / 2)}
          >
            <Minus size={12} />
          </button>
          <button
            title={zoom === null ? "Show actual size" : "Fit to view"}
            onClick={toggle}
          >
            {zoom === null ? "Fit" : `${Math.round(zoom * 1000) / 10}%`}
          </button>
          <button
            title="Zoom in"
            disabled={zoom !== null && zoom >= LARGEST}
            onClick={() => step(2)}
          >
            <Plus size={12} />
          </button>
        </div>
        {onSource && (
          <button
            className="diff-action"
            title="Edit as text"
            onClick={onSource}
          >
            <Code2 size={13} />
            Code
          </button>
        )}
        <button title="Refresh picture" onClick={onRefresh}>
          <RefreshCw size={14} />
        </button>
        <button title="Open in external editor" onClick={onEditor}>
          <ArrowUpRight size={14} />
        </button>
        <button title="Close tab" onClick={onClose}>
          <X size={15} />
        </button>
      </div>
      <div className="image-body">
        <Picture
          path={path}
          projectPath={projectPath}
          version={version}
          zoom={zoom}
          onClick={toggle}
          onLoaded={setPicture}
        />
      </div>
    </div>
  );
}
