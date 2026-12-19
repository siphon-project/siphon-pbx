import { describe, expect, it } from "vitest";
import type { QueueMember } from "./api/types";
import { agentSummary } from "./queueAgents";

const phone = (extension: string): QueueMember => ({ extension, priority: 1, dynamic: false });
const bot = (id: string): QueueMember => ({ bot: id, priority: 1, dynamic: false, max_concurrent: 2 });

describe("agentSummary", () => {
  it("counts phones and bots together and says how many of them are bots", () => {
    expect(agentSummary([phone("201"), phone("202"), bot("b1")])).toBe("3 agents (1 bot)");
    expect(agentSummary([bot("b1"), bot("b2")])).toBe("2 agents (2 bots)");
  });

  it("says nothing of bots for a queue that has none, and uses the singular for one agent", () => {
    expect(agentSummary([phone("201"), phone("202")])).toBe("2 agents");
    expect(agentSummary([phone("201")])).toBe("1 agent");
    expect(agentSummary([])).toBe("0 agents");
  });
});
