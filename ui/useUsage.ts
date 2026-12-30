import { useEffect, useMemo, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { cliUsage, onChatEvent, notify } from "./chatApi";
import { call, desktop } from "./ipc";
import { isMac } from "./keys";
import {
  summary,
  alertTransition,
  providers,
  setLiveRates,
  type PriceCache,
  type Turn,
  type Limits,
  type Quotas,
} from "./usageMetrics";

type Policy = { enabled: boolean; days: number; location: string };
export const labelKey = "levity.usage.sessionBilling";
const prefs = "levity.usage.limits",
  sent = "levity.usage.alerts";
function readLimits(): Limits {
  try {
    const value = JSON.parse(localStorage.getItem(prefs) ?? "{}");
    return {
      menu: isMac && value.menu === true,
      quota: Number(value.quota) || 0,
      budget: Number(value.budget) || 0,
    };
  } catch {
    return { menu: false, quota: 0, budget: 0 };
  }
}

// Multiple workspace windows can receive the same turn_end event.
async function sendAlerts({ alerts, unknown }: ReturnType<typeof summary>) {
  const send = async () => {
    const previous: string[] = JSON.parse(localStorage.getItem(sent) ?? "[]");
    const { fresh, next } = alertTransition(previous, alerts, unknown);
    if (fresh.length) await notify("Levity usage", fresh.join("\n"));
    localStorage.setItem(sent, JSON.stringify(next));
  };
  if (navigator.locks) await navigator.locks.request(sent, send);
  else await send();
}

export function useUsage(visible: boolean, open: () => void) {
  const [policy, setPolicy] = useState<Policy | null>(null);
  const [limits, setLimits] = useState(readLimits);
  const [rows, setRows] = useState<Turn[]>([]);
  const [error, setError] = useState("");
  const [warning, setWarning] = useState("");
  const [loaded, setLoaded] = useState(false);
  const [quota, setQuota] = useState<Quotas>({});
  const [prices, setPrices] = useState<PriceCache | null>(null);
  const [revision, refresh] = useState({ manual: false });
  const active =
    desktop &&
    (visible || limits.menu || limits.budget > 0 || limits.quota > 0);
  const needQuota = visible || limits.menu || limits.quota > 0;
  useEffect(() => {
    if (!desktop) return;
    const stop = listen("show-usage", open);
    const changed = listen<boolean>("usage-changed", ({ payload }) => {
      if (payload) {
        setRows([]);
        localStorage.removeItem(labelKey);
        localStorage.removeItem(sent);
      }
      refresh({ manual: false });
    });
    const sync = (e: StorageEvent) => {
      if (e.key === prefs) setLimits(readLimits());
    };
    window.addEventListener("storage", sync);
    return () => {
      void changed.then((fn) => fn());
      window.removeEventListener("storage", sync);
      void stop.then((fn) => fn());
    };
  }, [open]);
  useEffect(() => {
    if (!active) return;
    const stop = onChatEvent(({ event }) => {
      if (event.type === "turn_end") refresh({ manual: false });
      if (event.type === "usage_limit")
        setQuota((prev) => ({ ...prev, [event.usage.agent]: event.usage }));
    });
    const timer = setInterval(() => refresh({ manual: false }), 300000);
    return () => {
      clearInterval(timer);
      void stop.then((fn) => fn());
    };
  }, [active]);
  useEffect(() => {
    if (!active) return;
    let live = true;
    call<Policy>("usage_privacy", { next: null, clear: false }).then(
      (value) => {
        if (live) setPolicy(value);
      },
      (e) => {
        if (live) setWarning(String(e));
      },
    );
    call<Turn[]>("usage_history").then(
      (data) => {
        if (live) {
          setRows(data.sort((a, b) => b.ended - a.ended));
          setLoaded(true);
          setError("");
        }
      },
      (e) => {
        if (live) {
          setRows([]);
          setError(String(e));
        }
      },
    );
    if (visible) {
      call<PriceCache | null>("usage_prices", { refresh: revision.manual })
        .catch(() => null)
        .then((cache) => {
          if (!live) return;
          setLiveRates(cache?.models ?? null);
          setPrices(cache ?? null);
        });
    }
    if (needQuota)
      for (const agent of providers) {
        cliUsage({ agent, refresh: revision.manual })
          .catch(() => null)
          .then((result) => {
            if (live) setQuota((prev) => ({ ...prev, [agent]: result }));
          });
      }
    return () => {
      live = false;
    };
  }, [active, visible, needQuota, revision]);
  const status = useMemo(
    () => summary(error ? [] : rows, quota, limits),
    [rows, error, quota, limits],
  );
  useEffect(() => {
    if (!desktop || !isMac) return;
    if (!limits.menu) {
      void call("usage_menu", { title: null, lines: [] }).catch((e) =>
        setWarning(String(e)),
      );
    }
  }, [limits.menu]);
  useEffect(() => {
    if (!active || (!loaded && !error)) return;
    if (limits.menu)
      void call("usage_menu", {
        title: status.title,
        lines: status.lines,
      }).catch((e) => setWarning(String(e)));
    if (
      (!limits.quota || providers.every((a) => quota[a] !== undefined)) &&
      !error
    )
      void sendAlerts(status).catch((e) => setWarning(String(e)));
  }, [active, loaded, error, status, limits, quota]);
  function save(next: Limits) {
    localStorage.setItem(prefs, JSON.stringify(next));
    setWarning("");
    setLimits(next);
  }
  async function configure({ enabled, days }: Policy, clear: boolean) {
    const saved = await call<Policy>("usage_privacy", {
      next: clear ? null : { enabled, days },
      clear,
    });
    if (clear) {
      setRows([]);
      localStorage.removeItem(labelKey);
      localStorage.removeItem(sent);
    }
    setPolicy(saved);
    refresh({ manual: false });
  }
  return {
    policy,
    configure,
    limits,
    save,
    rows,
    error,
    warning,
    loaded,
    quota,
    prices,
    refresh,
    status,
  };
}
