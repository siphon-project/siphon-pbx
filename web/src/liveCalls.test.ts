import { describe, expect, it } from "vitest";
import fixture from "./api/live-calls.fixture.json";
import type { LiveCallList, LiveCallView } from "./api/types";
import { callAge, callParty, callPlace, unreachableWords } from "./liveCalls";
import type { Directory } from "./directory";

// What the server really sent, written by the API's own test (`the_live_calls_are_the_shape_the_web_app_reads`).
const sent = fixture as LiveCallList;
function callNamed(id: string): LiveCallView {
  const found = sent.calls.find((call) => call.id === id);
  if (!found) throw new Error(`the fixture has no call ${id}`);
  return found;
}
const ringing = callNamed("ringing@example.invalid");
const connected = callNamed("connected@example.invalid");

const directory = {
  loaded: true,
  extensions: [
    { number: "201", name: "Alex Morgan" },
    { number: "202", name: "Sam Carter" },
  ],
} as unknown as Directory;

describe("the live calls the server sends", () => {
  it("lists the ringing call first, oldest first, with nobody unreachable", () => {
    expect(sent.calls.map((call) => call.id)).toEqual(["ringing@example.invalid", "connected@example.invalid"]);
    expect(sent.unreachable_nodes).toEqual([]);
  });

  it("says who a ringing call is ringing, by name where the directory has one", () => {
    expect(callParty(ringing, directory)).toBe("Ringing 201 Alex Morgan, 202 Sam Carter");
  });

  it("says who a connected call is talking to, and the number alone for an extension the directory lacks", () => {
    expect(callParty(connected, directory)).toBe("Talking to 201 Alex Morgan");
    expect(callParty(connected, { ...directory, extensions: [] } as Directory)).toBe("Talking to 201");
  });

  it("says a call with nobody ringing or connected is still in its flow, answered or not", () => {
    expect(callParty({ ...ringing, ringing: [] }, directory)).toBe("In the flow, not answered");
    expect(callParty({ ...connected, connected_to: null }, directory)).toBe("Answered, in the flow");
  });

  it("names the flow, its version and the block", () => {
    expect(callPlace(ringing)).toBe("Main line v2, Reception");
    expect(callPlace(connected)).toBe("Main line v2");
  });

  it("counts a call's age from its start", () => {
    const started = Date.parse(ringing.started_at);
    expect(callAge(ringing, started + 42_000)).toBe("0:42");
    expect(callAge(ringing, started + 3_909_000)).toBe("1:05:09");
    // A clock a little behind the server's is not a negative age.
    expect(callAge(ringing, started - 5_000)).toBe("0:00");
  });
});

describe("a node that did not answer", () => {
  it("is named, and nothing is said when every node did", () => {
    expect(unreachableWords([])).toBeNull();
    expect(unreachableWords(["node-b"])).toBe("Node node-b did not answer, so its calls may be missing from this list.");
    expect(unreachableWords(["node-b", "node-c"])).toBe(
      "Nodes node-b, node-c did not answer, so their calls may be missing from this list.",
    );
  });
});
