import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import served from "../api/announcement-endpoints.fixture.json";
import provided from "../api/deployment-announcement-endpoint.fixture.json";
import type { AnnouncementEndpoint, ProvidedAnnouncementEndpoint } from "../api/types";
import type { Directory } from "../directory";
import { blockInfo, newBlock } from "../flow/catalogue";
import type { Block, Flow, FlowNode } from "../flow/model";
import { BlockForm } from "./BlockForm";
import { blockParams, blockTitle } from "./summary";

// The endpoints exactly as the server serialised them.
const endpoints = served.endpoints as AnnouncementEndpoint[];
const WEATHER = endpoints[0] as AnnouncementEndpoint;
const HOURS = endpoints[1] as AnnouncementEndpoint;
// What an organisation is served of the operator's endpoint, as the server wrote it.
const PROVIDED = provided.provided as ProvidedAnnouncementEndpoint;

function directoryWith(list: AnnouncementEndpoint[], operators: ProvidedAnnouncementEndpoint[] = []): Directory {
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
    numbers: [],
    voiceBots: [],
    announcementEndpoints: list,
    providedVoiceBot: [],
    providedAnnouncementEndpoint: operators,
    flows: [],
    transferDestinations: [],
  };
}

const remote = (endpoint: string): Extract<Block, { type: "remote_announcement" }> => ({
  type: "remote_announcement",
  endpoint,
});

function inspector(block: Block, list: AnnouncementEndpoint[], operators: ProvidedAnnouncementEndpoint[] = []): string {
  const node: FlowNode = { id: "remote", position: { x: 0, y: 0 }, block };
  const flow: Flow = { name: "Main line", nodes: [node], edges: [] };
  return renderToStaticMarkup(
    createElement(BlockForm, { node, flow, directory: directoryWith(list, operators), onChange: () => {}, onPick: () => {} }),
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

describe("the operator's endpoint in the picker", () => {
  it("is its own option, labelled as the operator's, beside the organisation's endpoints", () => {
    const form = inspector(remote(""), endpoints, [PROVIDED]);
    expect(form).toContain(`<option value="${PROVIDED.id}">Announcements (provided by the operator)</option>`);
    expect(form).toContain("Weather");
    // The control: with none provided the option is absent.
    expect(inspector(remote(""), endpoints)).not.toContain("provided by the operator");
  });

  it("is selectable with no endpoint of the organisation's own, with no link to make one", () => {
    const form = inspector(remote(PROVIDED.id), [], [PROVIDED]);
    expect(form).toContain(`<option value="${PROVIDED.id}" selected="">Announcements (provided by the operator)</option>`);
    expect(form).not.toContain("No announcement endpoints yet.");
    expect(form).not.toContain("no longer has");
    // The control: nothing provided and nothing of its own still sends the author to make one.
    expect(inspector(remote(""), [], [])).toContain("No announcement endpoints yet.");
  });

  it("still says an id that is neither the organisation's nor the operator's is gone", () => {
    const gone = "00000000-0000-4000-8000-000000000000";
    const form = inspector(remote(gone), [WEATHER], [PROVIDED]);
    expect(form).toContain(`<option value="${gone}" selected="">`);
    expect(form).toContain("an endpoint this organisation no longer has");
  });

  it("is named on the card of a block that names it", () => {
    const directory = directoryWith([], [PROVIDED]);
    expect(blockTitle(remote(PROVIDED.id), directory)).toBe("Announcements");
    expect(blockParams(remote(PROVIDED.id), directory).join(" ")).not.toContain(PROVIDED.id);
    expect(blockTitle(remote("00000000-0000-4000-8000-000000000000"), directory)).toBe("an endpoint that is gone");
  });
});
