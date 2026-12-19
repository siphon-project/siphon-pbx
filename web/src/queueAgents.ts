// How a queue's agents are counted and named where a queue is summarised: phones and voice bots are both agents.

import type { QueueMember } from "./api/types";

/** `3 agents`, or `3 agents (1 bot)` when some of them are voice bots; bots are counted among the agents. */
export function agentSummary(members: QueueMember[]): string {
  const bots = members.filter((member) => member.bot !== undefined).length;
  const total = `${members.length} ${members.length === 1 ? "agent" : "agents"}`;
  if (bots === 0) return total;
  return `${total} (${bots} ${bots === 1 ? "bot" : "bots"})`;
}
