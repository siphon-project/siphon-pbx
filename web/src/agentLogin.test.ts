import { describe, expect, it } from "vitest";
import queueAgentsFixture from "./api/queue-agents.fixture.json";
import type { AgentLogin, QueueAgents } from "./api/types";
import { actionChange, actionLabel, agentActions, agentStatus } from "./agentLogin";

// What the server answered a member who is always in one queue and on a break in another that they log in to.
const fixture = queueAgentsFixture as QueueAgents[];
const firstAgentOf = (index: number): AgentLogin => {
  const found = fixture[index]?.agents[0];
  if (!found) throw new Error(`the fixture has no agent in queue ${index}`);
  return found;
};
const alwaysIn = firstAgentOf(0);
const onABreak = firstAgentOf(1);

const agent = (overrides: Partial<AgentLogin>): AgentLogin => ({
  extension: "202",
  dynamic: true,
  logged_in: false,
  logged_in_at: null,
  paused: false,
  paused_at: null,
  pause_reason: null,
  ...overrides,
});

describe("an agent's own queues", () => {
  it("reads the shape the server emits (api/queue-agents.fixture.json)", () => {
    expect(fixture.map((entry) => entry.queue.name)).toEqual(["Sales", "Support"]);
    expect(alwaysIn.dynamic).toBe(false);
    expect(onABreak.pause_reason).toBe("lunch");
  });

  it("offers only a break to a phone that is always in the queue", () => {
    expect(agentStatus(alwaysIn)).toEqual({ label: "always in the queue", tone: "ok" });
    expect(agentActions(alwaysIn)).toEqual(["pause"]);
  });

  it("shows a break with its reason and offers only to end it", () => {
    expect(agentStatus(onABreak)).toEqual({ label: "on a break: lunch", tone: "warn" });
    expect(agentActions(onABreak)).toEqual(["resume"]);
    expect(agentStatus(agent({ logged_in: true, paused: true }))).toEqual({ label: "on a break", tone: "warn" });
  });

  it("offers logging in to a phone that logs in and is out, and a break or logging out once in", () => {
    expect(agentStatus(agent({}))).toEqual({ label: "logged out", tone: "idle" });
    expect(agentActions(agent({}))).toEqual(["log_in"]);
    expect(agentActions(agent({ logged_in: true }))).toEqual(["pause", "log_out"]);
    expect(agentStatus(agent({ logged_in: true }))).toEqual({ label: "logged in", tone: "ok" });
  });

  it("sends the change each action asks for, a break's reason trimmed and an empty one left out", () => {
    expect(actionChange("log_in")).toEqual({ logged_in: true });
    expect(actionChange("log_out")).toEqual({ logged_in: false });
    expect(actionChange("pause", "  lunch ")).toEqual({ paused: true, reason: "lunch" });
    expect(actionChange("pause", "   ")).toEqual({ paused: true });
    expect(actionChange("resume")).toEqual({ paused: false });
    expect(actionLabel("pause")).toBe("Take a break");
  });
});
