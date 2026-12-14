import { describe, expect, it } from "vitest";
import type {
  Ban,
  Binding,
  ClusterDone,
  Clustered,
  LiveCall,
  OperatorTrunkRegistration,
  Reading,
} from "./api/types";
import bansFixture from "./api/system-bans.fixture.json";
import callEndedFixture from "./api/system-call-ended.fixture.json";
import callsFixture from "./api/system-calls.fixture.json";
import banLiftedFixture from "./api/system-ban-lifted.fixture.json";
import registrationsFixture from "./api/system-registrations.fixture.json";
import trunkRegistrationsFixture from "./api/system-trunk-registrations.fixture.json";
import {
  actionSummary,
  bansByAddress,
  readingState,
  trunkStateTone,
  unreachableNotice,
} from "./system";

// What the server really sent, written by the API's own tests (the System cluster tests in
// `crates/siphon-pbx-api/tests/api.rs`), so these parse the real shape and not one imagined here.
const registrations = registrationsFixture as Clustered<Binding>;
const calls = callsFixture as Clustered<LiveCall>;
const bans = bansFixture as Clustered<Ban>;
const trunks = trunkRegistrationsFixture as Reading<OperatorTrunkRegistration[]>;
const banLifted = banLiftedFixture as ClusterDone;
const callEnded = callEndedFixture as ClusterDone;

describe("the registrations the server sends for a cluster", () => {
  it("label every row with the node that holds it, this node first", () => {
    expect(registrations.nodes).toEqual(["node-b", "node-a", "node-c"]);
    expect(registrations.value?.map((row) => [row.node, row.aor])).toEqual([
      ["node-b", "sip:202@office.test"],
      ["node-a", "sip:201@office.test"],
    ]);
  });

  it("are still a read reading when one node did not answer, and name that node", () => {
    expect(readingState(registrations)).toBe("read");
    expect(registrations.unreachable.map((problem) => problem.node)).toEqual(["node-c"]);
    const notice = unreachableNotice(registrations.unreachable);
    expect(notice).toContain("node node-c");
    expect(notice).toContain(registrations.unreachable[0]?.reason ?? "no reason");
  });

  it("say nothing about unreachable nodes when every node answered", () => {
    expect(unreachableNotice([])).toBeNull();
  });
});

describe("the live calls the server sends for a cluster", () => {
  it("name the node that carries each call, which is where a hang-up goes", () => {
    expect(calls.value?.map((call) => [call.node, call.call_id])).toEqual([
      ["node-b", "on-b@example.invalid"],
      ["node-a", "on-a@example.invalid"],
    ]);
  });
});

describe("the blocked sources the server sends for a cluster", () => {
  it("are merged by address with every node that holds the block, and the unreachable node is named", () => {
    const merged = bansByAddress(bans.value ?? []);
    expect(merged).toHaveLength(1);
    expect(merged[0]?.ip).toBe("192.0.2.7");
    expect(merged[0]?.holders.map((holder) => holder.node)).toEqual(["node-b", "node-a"]);
    expect(bans.unreachable.map((problem) => problem.node)).toEqual(["node-c"]);
  });

  it("keep two addresses apart, in the order they first appear", () => {
    const merged = bansByAddress([
      { node: "node-a", ip: "192.0.2.7", expires_remaining: 10 },
      { node: "node-a", ip: "192.0.2.8", expires_remaining: 20 },
      { node: "node-b", ip: "192.0.2.7", expires_remaining: 30 },
    ]);
    expect(merged.map((entry) => entry.ip)).toEqual(["192.0.2.7", "192.0.2.8"]);
    expect(merged[0]?.holders).toHaveLength(2);
  });
});

describe("what an action says it did", () => {
  it("names the nodes that took a lifted block and what each of the others said", () => {
    expect(banLifted.outcome).toBe("unbanned");
    const summary = actionSummary("the block was lifted", banLifted.nodes);
    expect(summary).toContain("the block was lifted on node-b, node-a");
    expect(summary).toContain("node node-c could not be reached");
  });

  it("says only what was done when the action was on one node", () => {
    expect(actionSummary("the call was ended", callEnded.nodes)).toBe("the call was ended");
  });

  it("never claims a success when no node took it", () => {
    const summary = actionSummary("the call was ended", [
      { node: "node-a", outcome: "not_found" },
      { node: "node-b", outcome: "node_unreachable", message: "timed out" },
    ]);
    expect(summary).not.toContain("ended on");
    expect(summary).toContain("node node-a does not hold it");
    expect(summary).toContain("node node-b could not be reached (timed out)");
  });
});

describe("the trunk registrations the server sends", () => {
  it("carry the trunk, organisation, owner, state, refresh, last response and failures", () => {
    const rows = trunks.value ?? [];
    expect(rows).toHaveLength(2);
    expect(rows[0]).toMatchObject({
      trunk_name: "Carrier",
      organisation: "Example Office",
      owner_node: "node-a",
      node: "node-a",
      state: "registered",
      failure_count: 0,
      status_code: null,
    });
    expect(rows[1]).toMatchObject({ state: "failed", status_code: 403, failure_count: 3 });
  });

  it("draw a failed registration differently from a registered one", () => {
    expect(trunkStateTone("registered")).toBe("ok");
    expect(trunkStateTone("failed")).toBe("crit");
    expect(trunkStateTone("deregistered")).toBe("idle");
  });
});
