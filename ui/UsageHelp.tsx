import { useEffect, useId, useState } from "react";
import { createPortal } from "react-dom";
import { Info } from "lucide-react";

const explanations: Record<string, string> = {
  "Plan limits":
    "Each bar shows how much you can still use before the limit resets.",
  "API costs":
    "This includes reported API costs across projects, excluding plan fees.",
  "Billing type":
    "Unknown means Levity couldn’t tell how a request was paid for.",
  Activity: "These totals reflect your project, date and billing filters.",
  "Reported tokens": "Tokens are small pieces of text the AI reads or writes.",
  Requests: "One request can involve several calls to the AI.",
  Sessions: "A session is one conversation and can contain many requests.",
  "Time on requests":
    "Times include approval waits and count overlapping requests separately.",
  "API estimate":
    "This adds up available estimates and may differ from your bill.",
  "API value":
    "What your token usage would roughly cost at standard pay-as-you-go API rates, including subscription turns. Rates refresh automatically every 4 days with built-in fallbacks.",
  "Usage breakdown":
    "Choose a measure. The rings, the table and the charts below all follow it.",
  Breakdown:
    "Sorted by the measure you chose. The colors in each bar show which agents did the work.",
  "Time of day":
    "Adds up all days in the selection, by the hour in which each request ended.",
  Projects: "Longer bars mean a project used more of the selected total.",
  Agents: "See which assistants accounted for the most usage.",
  Models: "See which AI engines your assistants used most.",
  "Usage over time":
    "Each bar covers one interval, with grey showing the previous period.",
  "Token counts": "The AI reads input, reuses cached input and writes output.",
};

export function UsageHelp({ topic }: { topic: string }) {
  const id = useId();
  const [position, setPosition] = useState<{
    left: number;
    top: number;
    transform?: string;
  } | null>(null);
  function show(button: HTMLButtonElement) {
    const rect = button.getBoundingClientRect();
    const above = rect.bottom + 80 >= window.innerHeight;
    setPosition({
      left: Math.min(
        window.innerWidth - 12 - Math.min(440, window.innerWidth - 24),
        Math.max(12, rect.left - 20),
      ),
      top: above ? rect.top - 4 : rect.bottom + 4,
      transform: above ? "translateY(-100%)" : undefined,
    });
  }
  useEffect(() => {
    if (!position) return;
    const hide = () => setPosition(null);
    function escape(e: KeyboardEvent) {
      if (e.key === "Escape") {
        e.stopPropagation();
        hide();
      }
    }
    window.addEventListener("keydown", escape, true);
    window.addEventListener("scroll", hide, true);
    window.addEventListener("resize", hide);
    return () => {
      window.removeEventListener("keydown", escape, true);
      window.removeEventListener("scroll", hide, true);
      window.removeEventListener("resize", hide);
    };
  }, [position]);
  return (
    <button
      type="button"
      className="usage-help"
      aria-label={"About " + topic}
      aria-describedby={id}
      onMouseEnter={(e) => show(e.currentTarget)}
      onFocus={(e) => show(e.currentTarget)}
      onClick={(e) => show(e.currentTarget)}
      onMouseLeave={() => setPosition(null)}
      onBlur={() => setPosition(null)}
    >
      <Info size={14} aria-hidden="true" />
      {!position && (
        <span hidden id={id}>
          {explanations[topic]}
        </span>
      )}
      {position &&
        createPortal(
          <span className="usage-tip" id={id} role="tooltip" style={position}>
            {explanations[topic]}
          </span>,
          document.body,
        )}
    </button>
  );
}
