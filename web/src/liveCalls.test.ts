import { describe, expect, it } from "vitest";
import fixture from "./api/live-calls.fixture.json";
import type { LiveCallList, LiveCallView } from "./api/types";
import {
  callAge,
  callParty,
  callPlace,
  canTranslate,
  translationLabel,
  translationRequest,
  unreachableWords,
} from "./liveCalls";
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
const talking = callNamed("talking@example.invalid");

const directory = {
  loaded: true,
  extensions: [
    { number: "201", name: "Alex Morgan" },
    { number: "202", name: "Sam Carter" },
  ],
} as unknown as Directory;

describe("the live calls the server sends", () => {
  it("lists the ringing call first, oldest first, with nobody unreachable", () => {
    expect(sent.calls.map((call) => call.id)).toEqual(["ringing@example.invalid", "connected@example.invalid", "talking@example.invalid"]);
    expect(sent.unreachable_nodes).toEqual([]);
  });

  it("says who a ringing call is ringing, by name where the directory has one", () => {
    expect(callParty(ringing, directory)).toBe("Ringing 201 Alex Morgan, 202 Sam Carter");
  });

  it("says who a connected call is talking to, and the number alone for an extension the directory lacks", () => {
    expect(callParty(connected, directory)).toBe("Talking to 201 Alex Morgan");
    expect(callParty(connected, { ...directory, extensions: [] } as Directory)).toBe("Talking to 201");
  });

  it("names the bot that took a call, as the server sent it, and says so when the bot is gone", () => {
    const withBots = {
      ...directory,
      voiceBots: [{ id: "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", name: "Assistant" }],
      providedVoiceBot: [],
    } as unknown as Directory;
    expect(talking.bot).toBe("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b");
    expect(callParty(talking, withBots)).toBe("Talking to bot Assistant");
    expect(callParty(talking, { ...withBots, voiceBots: [] } as unknown as Directory)).toBe("Talking to a bot");
    // The control: a call no bot has says nothing about one.
    expect(connected.bot).toBeNull();
    expect(callParty(connected, withBots)).toBe("Talking to 201 Alex Morgan");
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

describe("the translate toggle", () => {
  it("is read from what the server sent: the connected call is being translated and the ringing one is not", () => {
    expect(ringing.translation).toBe("off");
    expect(connected.translation).toBe("on");
    expect(sent.translator_available).toBe(false);
  });

  it("is offered only for a call connected to an extension, and only where there is a translator", () => {
    expect(canTranslate(connected, true)).toBe(true);
    // Each refusal beside the case that is offered: the same call with no translator, and a call nobody answered.
    expect(canTranslate(connected, false)).toBe(false);
    expect(canTranslate(ringing, true)).toBe(false);
    expect(canTranslate({ ...connected, connected_to: null }, true)).toBe(false);
  });

  it("asks to switch on a call that is off, off one that is on, and nothing while one is ending", () => {
    expect(translationRequest(ringing)).toBe(true);
    expect(translationRequest(connected)).toBe(false);
    expect(translationRequest({ ...connected, translation: "ending" })).toBeNull();
  });

  it("labels each state", () => {
    expect(translationLabel(ringing)).toBe("Translate");
    expect(translationLabel(connected)).toBe("Translating");
    expect(translationLabel({ ...connected, translation: "ending" })).toBe("Stopping…");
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
