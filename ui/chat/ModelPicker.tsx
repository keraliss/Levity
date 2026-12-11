import { useEffect, useRef, useState } from "react";
import { Check, ChevronUp, Eye, PowerOff, RefreshCw } from "lucide-react";
import {
  formatGb,
  type LocalModel,
  type Provider,
  type RuntimeStatus,
} from "../chatApi";

export type Catalog = {
  locals: LocalModel[] | null;
  localsError: string;
  others: Record<string, { models: string[]; error?: string }>;
};

export const baseName = (path: string) =>
  (path.split(/[\\/]/).pop() ?? path).replace(/\.gguf$/i, "");

type Effective = "stopped" | "loading" | "ready" | "error" | "idle";
const labels: Record<Effective, string> = {
  stopped: "Stopped",
  loading: "Loading…",
  ready: "Ready",
  error: "Error",
  idle: "Not loaded",
};

/** Status of the selected model, given the one global runtime. */
export function effectiveState(runtime: RuntimeStatus, model: string) {
  if (runtime.state === "stopped") return "stopped" as const;
  if (runtime.model && model && runtime.model !== model) return "idle" as const;
  return runtime.state;
}

export function ModelPicker({
  providers,
  provider,
  model,
  catalog,
  runtime,
  loading,
  onPick,
  onRefresh,
  onEject,
  openRequest = 0,
}: {
  /** Bumped by /model to open the menu. */
  openRequest?: number;
  providers: Provider[];
  provider: Provider | undefined;
  model: string;
  catalog: Catalog;
  runtime: RuntimeStatus;
  loading: boolean;
  onPick: (provider: Provider, model: string) => void;
  onRefresh: () => void;
  onEject: () => void;
}) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (openRequest) setOpen(true);
  }, [openRequest]);
  useEffect(() => {
    if (!open) return;
    const away = (e: MouseEvent) => {
      if (!root.current?.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", away);
    return () => document.removeEventListener("mousedown", away);
  }, [open]);

  const managed = provider?.kind === "managed";
  const state = managed ? effectiveState(runtime, model) : null;
  const locals = catalog.locals ?? [];
  const current = locals.find((m) => m.path === model);
  const name = model
    ? managed
      ? baseName(model)
      : model
    : loading
      ? "Loading…"
      : "Pick a model";
  // Loaded: real footprint. Before that: what loading it will cost on disk.
  const sameModel = !runtime.model || runtime.model === model;
  const bytes = !managed
    ? 0
    : state === "ready" && runtime.memoryBytes
      ? runtime.memoryBytes
      : (state === "loading" || state === "ready") &&
          sameModel &&
          runtime.modelBytes
        ? runtime.modelBytes
        : (current?.sizeBytes ?? 0);
  const status = state
    ? `${labels[state]}${bytes ? ` · ${formatGb(bytes)}` : ""}`
    : "";
  const others = providers.filter(
    (p) => p.kind !== "managed" && catalog.others[p.id]?.models.length,
  );
  const managedProvider = providers.find((p) => p.kind === "managed");

  return (
    <div className="model-picker" ref={root}>
      <button
        type="button"
        className="model-pill"
        aria-label="Model"
        aria-haspopup="listbox"
        aria-expanded={open}
        title={
          state === "error" && runtime.error
            ? runtime.error
            : model
              ? `${provider?.name}: ${model}`
              : "Choose a model"
        }
        onClick={() => setOpen(!open)}
      >
        <span className={`model-dot ${state ?? "ready"}`} />
        <span className="model-name">{name}</span>
        {status && <span className="model-status">{status}</span>}
        <ChevronUp size={11} />
      </button>
      {managed && runtime.state !== "stopped" && (
        <button
          type="button"
          className="icon-button"
          aria-label="Unload model"
          title="Unload model and free its memory"
          onClick={onEject}
        >
          <PowerOff size={13} />
        </button>
      )}
      {open && (
        <div
          className="model-menu"
          role="listbox"
          aria-label="Models"
          onKeyDown={(e) => {
            if (e.key === "Escape") {
              e.stopPropagation();
              setOpen(false);
            }
          }}
        >
          <div className="model-group">
            {managedProvider?.name ?? "Local models"}
          </div>
          {locals.map((m) => (
            <button
              type="button"
              role="option"
              aria-selected={managed && m.path === model}
              key={m.path}
              className="model-item"
              title={m.path}
              onClick={() => {
                setOpen(false);
                if (managedProvider) onPick(managedProvider, m.path);
              }}
            >
              <span className="model-item-main">
                <span className="model-item-name">{m.name}</span>
                {m.vision && (
                  <span
                    className="model-item-tag"
                    title="Can see images (mmproj projector found)"
                  >
                    <Eye size={11} />
                    vision
                  </span>
                )}
                <span className="model-item-size">{formatGb(m.sizeBytes)}</span>
                {managed && m.path === model && <Check size={12} />}
              </span>
              <span className="model-item-dir">{m.dir}</span>
            </button>
          ))}
          {!locals.length && (
            <div className="model-item-empty">
              {catalog.localsError || "No models found"}
            </div>
          )}
          {others.map((p) => (
            <div key={p.id}>
              <div className="model-group">{p.name}</div>
              {catalog.others[p.id].models.map((m) => (
                <button
                  type="button"
                  role="option"
                  aria-selected={provider?.id === p.id && m === model}
                  key={m}
                  className="model-item"
                  onClick={() => {
                    setOpen(false);
                    onPick(p, m);
                  }}
                >
                  <span className="model-item-main">
                    <span className="model-item-name">{m}</span>
                    {provider?.id === p.id && m === model && (
                      <Check size={12} />
                    )}
                  </span>
                </button>
              ))}
            </div>
          ))}
          <button
            type="button"
            className="model-item model-refresh"
            onClick={onRefresh}
          >
            <RefreshCw size={12} className={loading ? "spin" : ""} />
            Refresh
          </button>
        </div>
      )}
    </div>
  );
}
