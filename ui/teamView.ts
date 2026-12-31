import type { ChatEvent, TeamHelper } from "./chatApi";

/** The team of one chat, from the first helper until the next message. */
export type TeamView = {
  session: string;
  helpers: TeamHelper[];
  /** What the lead did last. */
  lead: string;
};

/** The team after `event`. Returns `view` itself when nothing changed. */
export function followTeam(
  view: TeamView | null,
  session: string,
  event: ChatEvent,
): TeamView | null {
  if (event.type === "team")
    return event.helpers.length
      ? {
          lead: "Sharing out the work",
          ...view,
          session,
          helpers: event.helpers,
        }
      : null;
  if (!view) return null;
  // The next message starts over; what the last team did stays in the chat.
  if (event.type === "user") return null;
  if (event.type === "status" && event.text.startsWith("Waiting for helpers"))
    return { ...view, lead: "Waiting for helpers" };
  if (event.type !== "tool_call" || event.parent) return view;
  const tool = event.name.split(/__|\./).pop();
  return {
    ...view,
    lead:
      tool === "wait_agents"
        ? "Waiting for helpers"
        : tool === "ask_agent"
          ? "Sharing out the work"
          : event.summary || "Working",
  };
}

export const helpersWorking = (view?: TeamView | null) =>
  view?.helpers.filter((h) => h.status === "running").length ?? 0;
