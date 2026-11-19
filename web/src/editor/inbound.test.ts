// What an inbound block says on the canvas, and which numbers a simulation may dial against it. The
// three ways a flow claims numbers all have to read on the card, and the card leads with the most
// specific one the flow has — otherwise a flow that takes a whole block looks like it takes nothing.

import { describe, expect, it } from "vitest";
import type { Directory } from "../directory";
import { dialledNumbers } from "../flow/model";
import type { Block } from "../flow/model";
import { blockParams, blockTitle } from "./summary";

// Nothing on an inbound card reads the directory; it is only there because the summary helpers take one.
const directory: Directory = {
  loaded: true,
  schedules: [],
  toggles: [],
  featureCodes: [],
  extensions: [],
  prompts: [],
  mailboxes: [],
  queues: [],
  trunks: [],
  numbers: [],
  voiceBots: [],
  announcementEndpoints: [],
  providedVoiceBot: [],
  providedAnnouncementEndpoint: [],
  flows: [],
  transferDestinations: [],
};

function inbound(claim: Partial<Extract<Block, { type: "inbound" }>>): Extract<Block, { type: "inbound" }> {
  return { type: "inbound", numbers: [], ranges: [], catch_all: false, ...claim };
}

describe("an inbound block's card", () => {
  it("leads with a number when the flow names one", () => {
    const block = inbound({ numbers: ["+15550100", "+15550101"], ranges: [{ from: "15550140", to: "15550149" }] });
    expect(blockTitle(block, directory)).toBe("+15550100");
    expect(blockParams(block, directory)).toEqual(["2 numbers", "1 more block"]);
  });

  it("leads with the block when the flow names no number", () => {
    const block = inbound({
      ranges: [
        { from: "15550140", to: "15550149" },
        { from: "15550160", to: "15550169" },
      ],
    });
    expect(blockTitle(block, directory)).toBe("15550140-15550149");
    // The title already carries the first block, so only the rest are counted here.
    expect(blockParams(block, directory)).toEqual(["1 more block"]);
  });

  it("leads with every other number when that is all the flow takes", () => {
    const block = inbound({ catch_all: true });
    expect(blockTitle(block, directory)).toBe("any other number");
    // Nothing more to say: the title is the whole claim, so it is not repeated underneath.
    expect(blockParams(block, directory)).toEqual([]);
  });

  it("says a flow takes every other number as well as what it names", () => {
    const block = inbound({ numbers: ["+15550100"], catch_all: true });
    expect(blockTitle(block, directory)).toBe("+15550100");
    expect(blockParams(block, directory)).toEqual(["any other number"]);
  });

  it("asks for a number when the flow claims nothing at all", () => {
    expect(blockTitle(inbound({}), directory)).toBe("no number yet");
    expect(blockParams(inbound({}), directory)).toEqual([]);
  });
});

describe("the numbers a simulation may dial", () => {
  it("are the ones the flow names and the first of each block it takes", () => {
    const block = inbound({
      numbers: ["+15550100"],
      ranges: [{ from: "15550140", to: "15550149" }],
    });
    expect(dialledNumbers(block)).toEqual(["+15550100", "15550140"]);
  });

  it("leave out a block still being typed, and are none for every other number alone", () => {
    expect(dialledNumbers(inbound({ ranges: [{ from: "", to: "" }] }))).toEqual([]);
    expect(dialledNumbers(inbound({ catch_all: true }))).toEqual([]);
  });
});
