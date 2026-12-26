// An agent's own place in a queue, as the You page shows it: where they stand and what they may do next. The
// server decides which phones are theirs (`GET /queues/agents`); this only reads one of them.

import type { AgentChange, AgentLogin } from "./api/types";

/** Where an agent stands in a queue, as a pill. */
export function agentStatus(agent: AgentLogin): { label: string; tone: "ok" | "warn" | "idle" } {
  if (!agent.logged_in) return { label: "logged out", tone: "idle" };
  if (agent.paused) {
    return { label: agent.pause_reason ? `on a break: ${agent.pause_reason}` : "on a break", tone: "warn" };
  }
  return { label: agent.dynamic ? "logged in" : "always in the queue", tone: "ok" };
}

/** One thing an agent may do from where they stand. */
export type AgentAction = "log_in" | "log_out" | "pause" | "resume";

/**
 * What an agent may do next, in the order the page offers it. Logging in and out is only for a phone that logs in
 * (`dynamic`): one that does not is always in the queue and can only take a break. A break needs the agent in the
 * queue, and ends before anything else.
 */
export function agentActions(agent: AgentLogin): AgentAction[] {
  if (!agent.logged_in) return agent.dynamic ? ["log_in"] : [];
  if (agent.paused) return ["resume"];
  return agent.dynamic ? ["pause", "log_out"] : ["pause"];
}

/** The label of an action's button. */
export function actionLabel(action: AgentAction): string {
  switch (action) {
    case "log_in":
      return "Log in";
    case "log_out":
      return "Log out";
    case "pause":
      return "Take a break";
    case "resume":
      return "End break";
  }
}

/** The change an action sends. A break's reason is trimmed, and an empty one is left out. */
export function actionChange(action: AgentAction, reason = ""): AgentChange {
  switch (action) {
    case "log_in":
      return { logged_in: true };
    case "log_out":
      return { logged_in: false };
    case "pause": {
      const trimmed = reason.trim();
      return trimmed ? { paused: true, reason: trimmed } : { paused: true };
    }
    case "resume":
      return { paused: false };
  }
}
