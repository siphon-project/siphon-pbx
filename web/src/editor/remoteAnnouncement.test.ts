import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import served from "../api/announcement-endpoints.fixture.json";
import type { AnnouncementEndpoint } from "../api/types";
import type { Directory } from "../directory";
import { blockInfo, newBlock } from "../flow/catalogue";
import type { Block, Flow, FlowNode } from "../flow/model";
import { BlockForm } from "./BlockForm";
import { blockParams, blockTitle } from "./summary";

// The endpoints exactly as the server serialised them.
const endpoints = served.endpoints as AnnouncementEndpoint[];
const WEATHER = endpoints[0] as AnnouncementEndpoint;
const HOURS = endpoints[1] as AnnouncementEndpoint;

function directoryWith(list: AnnouncementEndpoint[]): Directory {
  return {
    loaded: true,
    extensions: [],
    prompts: [],
    mailboxes: [],
    schedules: [],
    toggles: [],
    featureCodes: [],
    queues: [],
    trunks: [],
    voiceBots: [],
    announcementEndpoints: list,
    providedVoiceBot: [],
    transferDestinations: [],
  };
}

const remote = (endpoint: string): Extract<Block, { type: "remote_announcement" }> => ({
  type: "remote_announcement",
  endpoint,
});

function inspector(block: Block, list: AnnouncementEndpoint[]): string {
  const node: FlowNode = { id: "remote", position: { x: 0, y: 0 }, block };
  const flow: Flow = { name: "Main line", nodes: [node], edges: [] };
  return renderToStaticMarkup(
    createElement(BlockForm, { node, flow, directory: directoryWith(list), onChange: () => {}, onPick: () => {} }),
  );
}

describe("the remote announcement block in the palette", () => {
  it("sits in the prompts family, which carries the violet tint", () => {
    expect(blockInfo("remote_announcement").family).toBe("prompt");
    expect(blockInfo("announcement").family).toBe("prompt");
  });

  it("is added naming no endpoint", () => {
    expect(newBlock("remote_announcement", {})).toEqual(remote(""));
  });
});

describe("the endpoint picker in the inspector", () => {
  it("offers the organisation's endpoints by name and stores the id, never showing it", () => {
    const form = inspector(remote(""), endpoints);
    expect(form).toContain("Weather");
    expect(form).toContain("Opening hours");
    expect(form).toContain(`value="${WEATHER.id}"`);
    expect(form).not.toContain(`>${WEATHER.id}<`);
  });

  it("leaves the empty option chosen for a block naming none, beside the control that chooses one", () => {
    const empty = inspector(remote(""), endpoints);
    expect(empty).toContain('<option value="" selected="">');
    expect(empty).not.toContain(`<option value="${WEATHER.id}" selected="">`);
    const chosen = inspector(remote(HOURS.id), endpoints);
    expect(chosen).toContain(`<option value="${HOURS.id}" selected="">Opening hours</option>`);
    expect(chosen).not.toContain('<option value="" selected="">');
  });

  it("keeps an endpoint the organisation no longer has chosen, without spelling its id out", () => {
    const gone = "00000000-0000-4000-8000-000000000000";
    const form = inspector(remote(gone), [WEATHER]);
    expect(form).toContain(`<option value="${gone}" selected="">`);
    expect(form).toContain("an endpoint this organisation no longer has");
    expect(form).not.toContain(`>${gone}<`);
  });

  it("sends an author to the endpoints page while the organisation has none", () => {
    const form = inspector(remote(""), []);
    expect(form).toContain("No announcement endpoints yet.");
    expect(form).toContain('href="/announcement-endpoints"');
  });
});

describe("what the card of a remote announcement says", () => {
  it("names the endpoint, not its id", () => {
    expect(blockTitle(remote(WEATHER.id), directoryWith(endpoints))).toBe("Weather");
    expect(blockParams(remote(WEATHER.id), directoryWith(endpoints)).join(" ")).not.toContain(WEATHER.id);
  });

  it("says when no endpoint is named and when the one named is gone", () => {
    expect(blockTitle(remote(""), directoryWith(endpoints))).toBe("no endpoint");
    expect(blockTitle(remote("00000000-0000-4000-8000-000000000000"), directoryWith(endpoints))).toBe(
      "an endpoint that is gone",
    );
  });
});
