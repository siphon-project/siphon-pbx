import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { Directory } from "../directory";
import { blockInfo, newBlock } from "../flow/catalogue";
import { type Block, type Flow, type FlowNode, ports } from "../flow/model";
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
  trunks: [],
  voiceBots: [],
  announcementEndpoints: [],
  providedAnnouncementEndpoint: [],
  providedVoiceBot: [],
  transferDestinations: [],
};

const DEPARTMENT = "4d6e1f0a-3b5c-4a7d-8e9f-0a1b2c3d4e5f";

const goTo = (flow: string): Extract<Block, { type: "go_to_flow" }> => ({ type: "go_to_flow", flow });

describe("the go to flow block", () => {
  it("sits in the routing family and is added naming no flow", () => {
    expect(blockInfo("go_to_flow").family).toBe("route");
    expect(newBlock("go_to_flow", {})).toEqual(goTo(""));
  });

  it("has one output, for the flow not being there", () => {
    expect(ports(goTo(DEPARTMENT))).toEqual(["unavailable"]);
  });

  it("is titled by the flow it names, or says it names none", () => {
    expect(blockTitle(goTo(DEPARTMENT), directory)).toBe(DEPARTMENT);
    expect(blockTitle(goTo(""), directory)).toBe("no flow");
    expect(blockParams(goTo(DEPARTMENT), directory)).toEqual([]);
  });

  it("has an inspector that shows the flow it names", () => {
    const node: FlowNode = { id: "hand_over", position: { x: 0, y: 0 }, block: goTo(DEPARTMENT) };
    const flow: Flow = { name: "Main line", nodes: [node], edges: [] };
    const form = renderToStaticMarkup(createElement(BlockForm, { node, flow, directory, onChange: () => {}, onPick: () => {} }));
    expect(form).toContain(`value="${DEPARTMENT}"`);
  });
});
