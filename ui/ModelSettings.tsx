import { TeamSwitch } from "./chat/Team";
import { Fragment, useEffect, useState } from "react";
import { Plus, X } from "lucide-react";
import {
  SETTINGS_SAVED,
  cliModels,
  mcpBridgeInfo,
  settingsGet,
  settingsSet,
  type Approval,
  type CliModel,
  type McpBridgeInfo,
  type Provider,
  type Settings,
} from "./chatApi";

const claudeModes = [
  "manual",
  "acceptEdits",
  "dontAsk",
  "plan",
  "auto",
  "bypassPermissions",
];
const codexApprovals = ["untrusted", "on-request", "never"];
const codexSandboxes = ["read-only", "workspace-write", "danger-full-access"];

function Select({
  label,
  value,
  options,
  onChange,
}: {
  label: string;
  value: string;
  options: string[];
  onChange: (value: string) => void;
}) {
  const all = options.includes(value) ? options : [value, ...options];
  return (
    <>
      <label>{label}</label>
      <select
        aria-label={label}
        value={value}
        onChange={(e) => onChange(e.target.value)}
      >
        {all.map((o) => (
          <option key={o}>{o}</option>
        ))}
      </select>
    </>
  );
}

function ModelSelect({
  label,
  value,
  models,
  onChange,
}: {
  label: string;
  value: string;
  models: CliModel[];
  onChange: (value: string) => void;
}) {
  const options: CliModel[] = models.length
    ? models
    : [{ value: "", label: "Default (CLI default)", efforts: [] }];
  const hasValue = options.some((m) => m.value === value);
  const all = hasValue
    ? options
    : [...options, { value, label: value, efforts: [] }];
  return (
    <>
      <label>{label}</label>
      <select
        aria-label={label}
        value={value}
        onChange={(e) => onChange(e.target.value)}
      >
        {all.map((m) => (
          <option key={m.value || "__default__"} value={m.value}>
            {m.label}
          </option>
        ))}
      </select>
    </>
  );
}

export function ModelSettings({
  onError,
  project,
}: {
  project?: string;
  onError: (e: string) => void;
}) {
  const [draft, setDraft] = useState<Settings | null>(null);
  const [bridge, setBridge] = useState<McpBridgeInfo | null>(null);
  const [agentModels, setAgentModels] = useState<
    Record<"claude" | "codex" | "agy", CliModel[]>
  >({ claude: [], codex: [], agy: [] });
  const [saved, setSaved] = useState(false);
  const [failed, setFailed] = useState("");
  useEffect(() => {
    settingsGet()
      .then(setDraft)
      .catch((e) => setFailed(String(e instanceof Error ? e.message : e)));
    mcpBridgeInfo()
      .then(setBridge)
      .catch(() => {});
    for (const agent of ["claude", "codex", "agy"] as const) {
      cliModels({ agent })
        .then((list) => setAgentModels((prev) => ({ ...prev, [agent]: list })))
        .catch(() => {});
    }
  }, []);
  if (failed) return <p className="form-hint">{failed}</p>;
  if (!draft) return <p className="form-hint">Loading…</p>;
  const set = (change: Partial<Settings>) => {
    setDraft({ ...draft, ...change });
    setSaved(false);
  };
  const setProvider = (id: string, change: Partial<Provider>) =>
    set({
      providers: draft.providers.map((p) =>
        p.id === id ? { ...p, ...change } : p,
      ),
    });
  const save = async () => {
    try {
      await settingsSet(draft);
      setDraft(await settingsGet());
      mcpBridgeInfo()
        .then(setBridge)
        .catch(() => {});
      setSaved(true);
      window.dispatchEvent(new Event(SETTINGS_SAVED));
    } catch (e) {
      onError(String(e instanceof Error ? e.message : e));
    }
  };
  return (
    <div>
      <div className="form-section">LOCAL MODELS</div>
      <div className="form-grid">
        <label>Model folders</label>
        <div className="dir-list">
          {draft.modelDirs.map((d, i) => (
            <div className="dir-row" key={i}>
              <input
                aria-label={`Model folder ${i + 1}`}
                value={d}
                onChange={(e) =>
                  set({
                    modelDirs: draft.modelDirs.map((x, j) =>
                      j === i ? e.target.value : x,
                    ),
                  })
                }
              />
              <button
                className="icon-button"
                aria-label={`Remove model folder ${i + 1}`}
                title="Remove folder"
                onClick={() =>
                  set({ modelDirs: draft.modelDirs.filter((_, j) => j !== i) })
                }
              >
                <X size={13} />
              </button>
            </div>
          ))}
          <button
            className="secondary"
            onClick={() => set({ modelDirs: [...draft.modelDirs, ""] })}
          >
            <Plus size={13} />
            Add folder
          </button>
        </div>
        <label>llama-server path</label>
        <input
          aria-label="llama-server path"
          value={draft.llamaServerPath}
          placeholder="auto-detect"
          onChange={(e) => set({ llamaServerPath: e.target.value })}
        />
        <label>Unload after idle (min)</label>
        <input
          aria-label="Unload after idle minutes"
          type="number"
          min={0}
          value={draft.idleMinutes}
          onChange={(e) =>
            set({ idleMinutes: Math.max(0, Number(e.target.value) || 0) })
          }
        />
        <label>Context length</label>
        <input
          aria-label="Context length"
          type="number"
          min={512}
          step={1024}
          value={draft.contextLength}
          onChange={(e) => set({ contextLength: Number(e.target.value) || 0 })}
        />
        <label>KV cache type</label>
        <select
          aria-label="KV cache type"
          value={draft.kvCacheType}
          onChange={(e) => set({ kvCacheType: e.target.value })}
        >
          <option value="f16">f16 (most memory, best quality)</option>
          <option value="q8_0">q8_0 (about half the memory)</option>
          <option value="q4_0">q4_0 (about a quarter, lowest quality)</option>
        </select>
      </div>
      <p className="form-hint">
        The KV cache grows with context length; q8_0 roughly halves it versus
        f16. Folders are scanned for .gguf files. 0 minutes keeps a model loaded
        until you eject it. Context length and KV cache apply on the next model
        load.
      </p>

      <div className="form-section">PROVIDERS</div>
      <p className="form-hint">
        Provider keys are saved in your system keyring. Use HTTPS for remote
        providers.
      </p>
      {draft.providers.map((p) => (
        <div className="provider-card" key={p.id}>
          <div className="form-grid">
            <label>Name</label>
            <input
              aria-label="Provider name"
              value={p.name}
              onChange={(e) => setProvider(p.id, { name: e.target.value })}
            />
            <label>Kind</label>
            <select
              aria-label="Provider kind"
              disabled={p.kind === "managed"}
              value={p.kind}
              onChange={(e) =>
                setProvider(p.id, { kind: e.target.value as Provider["kind"] })
              }
            >
              <option value="ollama">Ollama (native API)</option>
              <option value="openai">OpenAI-compatible</option>
              {p.kind === "managed" && (
                <option value="managed">Managed (built in)</option>
              )}
            </select>
            {p.kind !== "managed" && (
              <>
                <label>Base URL</label>
                <input
                  aria-label="Provider base URL"
                  value={p.baseUrl}
                  placeholder="http://localhost:11434"
                  onChange={(e) =>
                    setProvider(p.id, { baseUrl: e.target.value })
                  }
                />
                <label>API key</label>
                <input
                  aria-label="Provider API key"
                  type="password"
                  autoComplete="off"
                  value={p.apiKey ?? ""}
                  placeholder={
                    p.apiKey === ""
                      ? "Removed on save"
                      : p.keyRef
                        ? "Key saved · type to replace"
                        : "optional"
                  }
                  onChange={(e) =>
                    setProvider(p.id, {
                      apiKey: e.target.value.trim() || undefined,
                    })
                  }
                />
                {p.keyRef && (
                  <>
                    <span />
                    <div>
                      {p.keyRef === "migration-pending" && (
                        <p role="alert">
                          Your old key is still in settings.json. Unlock your
                          system keyring and save again, or remove the key.
                        </p>
                      )}
                      <button
                        className="remove"
                        onClick={() =>
                          setProvider(p.id, {
                            apiKey: p.apiKey === "" ? undefined : "",
                          })
                        }
                      >
                        {p.apiKey === ""
                          ? "Keep saved key"
                          : "Remove saved key"}
                      </button>
                    </div>
                  </>
                )}
              </>
            )}
            <span />
            {p.kind === "managed" ? (
              <span className="form-hint">
                Built in. Runs GGUF files from your model folders.
              </span>
            ) : (
              <button
                className="remove"
                onClick={() =>
                  set({
                    providers: draft.providers.filter((x) => x.id !== p.id),
                    defaultProvider:
                      draft.defaultProvider === p.id
                        ? (draft.providers.find((x) => x.id !== p.id)?.id ?? "")
                        : draft.defaultProvider,
                  })
                }
              >
                Remove provider
              </button>
            )}
          </div>
        </div>
      ))}
      <button
        className="secondary"
        onClick={() =>
          set({
            providers: [
              ...draft.providers,
              {
                id: crypto.randomUUID(),
                name: "New provider",
                kind: "openai",
                baseUrl: "http://localhost:1234/v1",
              },
            ],
          })
        }
      >
        <Plus size={13} />
        Add provider
      </button>

      <div className="form-section">LOCAL AGENT DEFAULTS</div>
      <div className="form-grid">
        <label>Default provider</label>
        <select
          aria-label="Default provider"
          value={draft.defaultProvider}
          onChange={(e) => set({ defaultProvider: e.target.value })}
        >
          {draft.providers.map((p) => (
            <option key={p.id} value={p.id}>
              {p.name}
            </option>
          ))}
        </select>
        <label>Default model</label>
        <input
          aria-label="Default model"
          value={draft.defaultModel}
          placeholder="(first model the provider lists)"
          onChange={(e) => set({ defaultModel: e.target.value })}
        />
        <label>Approval</label>
        <select
          aria-label="Default approval"
          value={draft.approval}
          onChange={(e) => set({ approval: e.target.value as Approval })}
        >
          <option value="auto">Auto-approve all tools</option>
          <option value="ask-writes">Ask before writes and commands</option>
          <option value="ask-all">Ask before every tool</option>
        </select>
        <label>Extra system prompt</label>
        <textarea
          aria-label="Extra system prompt"
          value={draft.systemPrompt}
          placeholder="Extra instructions appended to the agent's system prompt"
          onChange={(e) => set({ systemPrompt: e.target.value })}
        />
      </div>

      <div className="form-section">CLAUDE CODE, CODEX &amp; ANTIGRAVITY</div>
      <div className="form-grid">
        <ModelSelect
          label="Claude default model"
          value={draft.claudeDefaultModel ?? ""}
          models={agentModels.claude}
          onChange={(v) => set({ claudeDefaultModel: v })}
        />
        <Select
          label="Claude permission mode"
          value={draft.claudePermissionMode}
          options={claudeModes}
          onChange={(v) => set({ claudePermissionMode: v })}
        />
        <ModelSelect
          label="Codex default model"
          value={draft.codexDefaultModel ?? ""}
          models={agentModels.codex}
          onChange={(v) => set({ codexDefaultModel: v })}
        />
        <Select
          label="Codex approval"
          value={draft.codexApproval}
          options={codexApprovals}
          onChange={(v) => set({ codexApproval: v })}
        />
        <Select
          label="Codex sandbox"
          value={draft.codexSandbox}
          options={codexSandboxes}
          onChange={(v) => set({ codexSandbox: v })}
        />
        <ModelSelect
          label="Antigravity default model"
          value={draft.agyDefaultModel ?? ""}
          models={agentModels.agy}
          onChange={(v) => set({ agyDefaultModel: v })}
        />
        <label>Antigravity CLI path</label>
        <input
          aria-label="Antigravity CLI path"
          value={draft.agyPath ?? ""}
          placeholder="(auto-discover agy on PATH)"
          onChange={(e) => set({ agyPath: e.target.value })}
        />
        <label>Antigravity auto-approve</label>
        <select
          aria-label="Antigravity auto-approve"
          value={(draft.agyAutoApprove ?? true) ? "auto" : "manual"}
          onChange={(e) => set({ agyAutoApprove: e.target.value === "auto" })}
        >
          <option value="auto">
            Auto-approve tools (--dangerously-skip-permissions)
          </option>
          <option value="manual">Prompt / CLI default</option>
        </select>
      </div>
      <p className="form-hint">
        Changes to Claude, Codex, and Antigravity options apply to newly started
        tabs, not ones already running.
      </p>
      <div className="form-section">LONG CONVERSATIONS</div>
      <p className="form-hint">
        An agent reads the whole conversation again at every step, so a long one
        uses most of your tokens. Levity has Claude and Codex summarize it
        earlier, and has Claude do so before a break of an hour. The full chat
        stays visible, but an agent may have to look up a detail again.
      </p>
      <TeamSwitch
        label="Save tokens in long conversations"
        checked={draft.saveTokens !== false}
        onChange={(saveTokens) => set({ saveTokens })}
      />
      <div className="form-section">TEAM MODE</div>
      <p className="form-hint">
        Agents can send project context to other providers through Levity and
        use their quotas. These settings apply to new delegations across all
        windows. Direct chats stay available. Reservations require both agents
        to report the same project root.
      </p>
      <TeamSwitch
        label="Team Mode for all projects"
        checked={draft.teamEnabled !== false}
        onChange={(teamEnabled) => set({ teamEnabled })}
      />
      <div className="form-grid">
        {Object.entries({
          claude: "Claude Code",
          "codex-api": "Codex · API",
          codex: "Codex",
          agy: "Antigravity",
        }).map(([id, name]) => {
          const rule = draft.teamTargets?.[id];
          return (
            <Fragment key={id}>
              <label htmlFor={`team-${id}`}>{name}</label>
              <select
                id={`team-${id}`}
                style={{ minWidth: 0 }}
                disabled={draft.teamEnabled === false}
                value={rule === null ? "off" : (rule ?? "all")}
                onChange={(e) => {
                  const teamTargets = { ...draft.teamTargets };
                  const value = e.target.value;
                  if (value === "all") delete teamTargets[id];
                  else teamTargets[id] = value === "off" ? null : value;
                  set({ teamTargets });
                }}
              >
                <option value="all">All projects</option>
                <option value="off">Off</option>
                {rule && rule !== project && (
                  <option value={rule}>Only in {rule}</option>
                )}
                {project && <option value={project}>Only in {project}</option>}
              </select>
            </Fragment>
          );
        })}
      </div>
      <div className="form-grid">
        <label htmlFor="codex-key">Codex API key</label>
        <input
          id="codex-key"
          type="password"
          autoComplete="off"
          value={draft.codexApiKey ?? ""}
          placeholder={
            draft.codexApiKey === ""
              ? "Removed on save"
              : draft.codexKeyRef
                ? "Saved · enter to replace"
                : "OpenAI API key"
          }
          onChange={(e) =>
            set({ codexApiKey: e.target.value.trim() || undefined })
          }
        />
      </div>
      {draft.codexKeyRef && (
        <button
          type="button"
          onClick={() =>
            set({ codexApiKey: draft.codexApiKey === "" ? undefined : "" })
          }
        >
          {draft.codexApiKey === "" ? "Undo removal" : "Remove Codex API key"}
        </button>
      )}
      <p className="form-hint">
        Saved in the system credential store. Enable Codex · API in Claude’s
        Team menu for each trusted project. API calls are billed separately.
      </p>
      {bridge && (
        <>
          <div className="form-section">AGENT-TO-AGENT MCP BRIDGE</div>
          <div className="mcp-bridge-card">
            <div className="mcp-bridge-head">
              <span
                className={`local-dot ${bridge.running ? "" : "offline"}`}
              />
              <b>
                {bridge.running
                  ? "Levity MCP bridge active"
                  : "Levity MCP bridge stopped"}
              </b>
              {bridge.running && (
                <code className="mcp-bridge-url">{bridge.url}</code>
              )}
            </div>
            <p className="form-hint">
              Agents can call <code>ask_agent</code> and{" "}
              <code>list_agents</code> to delegate to Claude Code, Antigravity
              and Codex (read-only plan mode by default).
              {bridge.agySynced
                ? " Synced to Antigravity MCP config while Levity is open."
                : ""}
            </p>
            {bridge.agents.length > 0 && (
              <div className="mcp-agent-pills">
                {bridge.agents.map((a) => (
                  <span
                    key={a.id}
                    className={`mcp-agent-pill ${a.available ? "on" : "off"}`}
                    title={a.detail}
                  >
                    <span className={`agent-dot ${a.id}`} />
                    {a.name}
                  </span>
                ))}
              </div>
            )}
          </div>
        </>
      )}
      <div className="settings-actions">
        <button className="commit" onClick={() => void save()}>
          Save settings
        </button>
        {saved && <span className="saved-note">Saved</span>}
      </div>
    </div>
  );
}
