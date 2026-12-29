import { useState } from "react";
import { useConfirmation } from "./useConfirmation";
import type { useUsage } from "./useUsage";

export function UsagePrivacy({
  policy,
  configure,
}: ReturnType<typeof useUsage>) {
  const { confirm, dialog } = useConfirmation();
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  async function change(next: typeof policy, clear = false) {
    if (!policy || !next) return;
    if (
      clear &&
      !(await confirm(
        "Delete all usage history?",
        "Removes local usage records and session labels across all projects. Chats, settings and previously exported files stay intact.",
        "Delete history",
      ))
    )
      return;
    if (
      !clear &&
      next.days &&
      (!policy.days || next.days < policy.days) &&
      !(await confirm(
        "Shorten history?",
        "Records older than " +
          next.days +
          " days will be permanently deleted.",
        "Apply limit",
      ))
    )
      return;
    setBusy(true);
    try {
      await configure(next, clear);
      setNotice(clear ? "Usage history deleted." : "Saved on this device.");
    } catch (e) {
      setNotice(String(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <>
      <details className="usage-privacy">
        <summary>
          {policy
            ? "Local history " + (policy.enabled ? "on" : "off")
            : "Local history"}{" "}
          · Privacy &amp; data
        </summary>
        <p>
          Levity never uploads your usage history. It stores project paths,
          session IDs, agent and model names, timing, token counts and cost
          estimates on this device. Messages and API keys are excluded.
        </p>
        <p>
          Quota checks use provider tools, which may contact their own services.
          Chats are saved separately. Deleting a chat keeps its usage history.
        </p>
        {policy && (
          <>
            <div className="usage-controls">
              <label>
                <input
                  type="checkbox"
                  checked={policy.enabled}
                  disabled={busy}
                  onChange={(e) =>
                    change({ ...policy, enabled: e.target.checked })
                  }
                />{" "}
                Record usage on this device
              </label>
              <label>
                Keep history{" "}
                <select
                  disabled={busy}
                  value={policy.days}
                  onChange={(e) =>
                    change({ ...policy, days: Number(e.target.value) })
                  }
                >
                  {[7, 30, 90, 0].map((days) => (
                    <option value={days} key={days}>
                      {days ? days + " days" : "Forever"}
                    </option>
                  ))}
                </select>
              </label>
              <button disabled={busy} onClick={() => change(policy, true)}>
                Delete history
              </button>
            </div>
            {!policy.enabled && (
              <p>
                Recording is off. New requests won’t count toward Insights or
                budget alerts. Earlier history stays until it expires or you
                delete it.
              </p>
            )}
            <details>
              <summary>View storage location</summary>
              <code>{policy.location}</code>
            </details>
          </>
        )}
        {notice && <p role="status">{notice}</p>}
      </details>
      {dialog}
    </>
  );
}
