// What a Dial out block says about the trunks it uses, on the canvas.
//
// A dial out either lists its trunks or takes every outbound trunk the organisation has when the call
// is placed. Someone reading a flow they did not draw should be able to tell the two apart without
// opening the block, because only the second keeps working when a trunk is replaced.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { type Block, CALLER_ID_LABELS, DIVERT_CALLER_IDS, PREPARED_NUMBER } from "../flow/model";
import type { Trunk } from "../api/types";
import type { Directory } from "../directory";
import { BlockForm } from "./BlockForm";
import { blockParams, blockTitle } from "./summary";

const directory: Directory = {
  loaded: true,
  extensions: [],
  prompts: [],
  mailboxes: [],
  schedules: [],
  toggles: [],
  featureCodes: [],
  queues: [],
  trunks: [
    { id: "11111111-1111-4111-8111-111111111111", name: "carrier" },
    { id: "22222222-2222-4222-8222-222222222222", name: "backup" },
  ] as unknown as Trunk[],
  numbers: [],
  voiceBots: [],
  announcementEndpoints: [],
  providedVoiceBot: [],
  providedAnnouncementEndpoint: [],
  flows: [],
  transferDestinations: [],
};

const dialOut = (trunks: string[], everyOutboundTrunk?: boolean): Block => ({
  type: "dial_out",
  trunks,
  every_outbound_trunk: everyOutboundTrunk,
  number: { form: "e164" },
  caller_id: { from: "trunk" },
  ring_secs: 30,
});

describe("a Dial out block", () => {
  it("says it uses every outbound trunk when it names none", () => {
    expect(blockTitle(dialOut([], true), directory)).toBe("every outbound trunk");
  });

  it("names its listed trunks otherwise, and says when it has none", () => {
    expect(blockTitle(dialOut(["11111111-1111-4111-8111-111111111111"]), directory)).toBe("carrier");
    expect(
      blockTitle(
        dialOut(["11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222"]),
        directory,
      ),
    ).toBe("carrier +1");
    expect(blockTitle(dialOut([]), directory)).toBe("no trunk");
  });

  it("says it calls WhatsApp from its business number, and names the trunk when it is not that", () => {
    const toWhatsApp = { ...dialOut([]), whatsapp: { business_number: "+442079460120" } } as Block;
    expect(blockTitle(toWhatsApp, directory)).toBe("WhatsApp from +442079460120");
    expect(blockTitle(dialOut(["11111111-1111-4111-8111-111111111111"]), directory)).toBe("carrier");
  });

  const callingTheBotsNumber = { ...dialOut([], true), to: { from: "variable", name: PREPARED_NUMBER } } as Block;

  it("says on the canvas when it calls the number a bot gave, and nothing when it calls the dialled one", () => {
    expect(blockParams(callingTheBotsNumber, directory)).toEqual(["the number the bot gave", "30 s"]);
    expect(blockParams(dialOut([], true), directory)).toEqual(["30 s"]);
  });

  it("offers the choice of number, for a trunk and for WhatsApp alike", () => {
    const form = (block: Block) =>
      renderToStaticMarkup(
        createElement(BlockForm, {
          node: { id: "out", position: { x: 0, y: 0 }, block },
          flow: { name: "Main line", nodes: [], edges: [] },
          directory,
          onChange: () => {},
          onPick: () => {},
        }),
      );
    expect(form(dialOut([], true))).toContain('<option value="dialled" selected="">');
    expect(form(callingTheBotsNumber)).toContain('<option value="prepared" selected="">');
    const onWhatsApp = { ...callingTheBotsNumber, whatsapp: { business_number: "+442079460120" } } as Block;
    expect(form(onWhatsApp)).toContain('<option value="prepared" selected="">');
  });

  it("says on the canvas when it tries the inbound trunk first and when it shows the number that was dialled", () => {
    const both = {
      ...dialOut([], true),
      inbound_trunk_first: true,
      caller_id: { from: "called_number" },
    } as Block;
    expect(blockParams(both, directory)).toEqual(["the inbound trunk first", "shows the number dialled", "30 s"]);
    // The control: without either setting the block says only how long it rings.
    expect(blockParams(dialOut([], true), directory)).toEqual(["30 s"]);
  });

  it("offers the inbound trunk setting, on when the block has it and off when it has not, but not to WhatsApp", () => {
    const form = (block: Block) =>
      renderToStaticMarkup(
        createElement(BlockForm, {
          node: { id: "out", position: { x: 0, y: 0 }, block },
          flow: { name: "Main line", nodes: [], edges: [] },
          directory,
          onChange: () => {},
          onPick: () => {},
        }),
      );
    const label = "Try the trunk the call came in on first";
    expect(form(dialOut([], true))).toContain(label);
    const checked = (block: Block) =>
      new RegExp(`aria-checked="(true|false)" aria-label="${label}"`).exec(form(block))?.[1];
    expect(checked(dialOut([], true))).toBe("false");
    expect(checked({ ...dialOut([], true), inbound_trunk_first: true } as Block)).toBe("true");
    const onWhatsApp = { ...dialOut([]), whatsapp: { business_number: "+442079460120" } } as Block;
    expect(form(onWhatsApp)).not.toContain(label);
  });

  it("offers the number that was dialled as a caller ID to a dial out and never to a divert", () => {
    expect(Object.keys(CALLER_ID_LABELS)).toContain("called_number");
    expect(DIVERT_CALLER_IDS).not.toContain("called_number");
    // Everything a divert offers is still a caller ID the labels know.
    for (const from of DIVERT_CALLER_IDS) expect(CALLER_ID_LABELS[from]).toBeTruthy();
  });
});
