import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import fixture from "../api/cdrs.fixture.json";
import type { CdrDelivery as Delivery, CdrDeliveryRead } from "../api/types";
import { receiverProblem } from "../recordingDelivery";
import { CdrDelivery, DeliveryTable, inUse } from "./CdrDelivery";

afterEach(() => {
  vi.unstubAllGlobals();
});

const read = fixture.organisation_receiver as unknown as CdrDeliveryRead;
const deliveries = fixture.deliveries as unknown as Delivery[];

describe("the CDR delivery page", () => {
  it("says what happens to the records before anything is read", () => {
    vi.stubGlobal("fetch", vi.fn(async (_url: string) => new Response("[]", { status: 200 })));
    const markup = renderToStaticMarkup(createElement(CdrDelivery));
    expect(markup).toContain("CDR delivery");
    expect(markup).toContain("X-Siphon-Signature");
    expect(markup).toContain("dedupe on");
    expect(markup).toContain("Reading where call records go");
    expect(markup).toContain("Loading…");
  });

  it("says where the records go for each way the receivers can be set", () => {
    expect(inUse(null)).toContain("Reading");
    expect(inUse(read)).toContain("https://own.example.com/cdrs");
    expect(inUse(read)).toContain("The operator's receiver, https://deployment.example.com/cdrs, gets them as well.");
    expect(inUse({ ...read, own: null, own_in_use: false })).toContain("You have no receiver of your own");
    expect(inUse({ ...read, own: null, own_in_use: false, deployment_url: null })).toContain("No receiver is set");
    // The control beside each: a receiver that is set but not used says why.
    const off = inUse({ ...read, own: { ...(read.own as NonNullable<CdrDeliveryRead["own"]>), enabled: false }, own_in_use: false });
    expect(off).toContain("switched off");
    expect(inUse({ ...read, own_in_use: false })).toContain("does not allow");
  });

  it("holds the form to an address and a token before it is sent", () => {
    expect(receiverProblem("", "t", false)).toMatch(/address/);
    expect(receiverProblem("ftp://receiver.example.com", "t", false)).toMatch(/https/);
    expect(receiverProblem("https://receiver.example.com/cdrs", "", false)).toMatch(/token/);
    // A stored token makes the field optional, which is how a save keeps it.
    expect(receiverProblem("https://receiver.example.com/cdrs", "", true)).toBeNull();
    expect(receiverProblem("https://receiver.example.com/cdrs", "has space", false)).toMatch(/spaces/);
  });
});

describe("the deliveries list", () => {
  it("shows each delivery's state, tries and a Resend only for one that is not queued", () => {
    const rows: Delivery[] = [
      { ...(deliveries[0] as Delivery), id: 3, state: "due" },
      { ...(deliveries[0] as Delivery), id: 2, state: "dead", attempts: 8, last_error: "connection refused", last_status: null },
      { ...(deliveries[0] as Delivery), id: 1, state: "delivered", attempts: 1 },
    ];
    const markup = renderToStaticMarkup(createElement(DeliveryTable, { deliveries: rows, onResend: () => undefined }));
    expect(markup).toContain('class="pill idle">Queued');
    expect(markup).toContain('class="pill crit">Given up');
    expect(markup).toContain('class="pill ok">Delivered');
    expect(markup).toContain("connection refused");
    const buttons = markup.match(/<button[^>]*>Resend<\/button>/g) ?? [];
    expect(buttons).toHaveLength(3);
    expect(buttons.filter((button) => button.includes("disabled"))).toHaveLength(1);
    expect(buttons[0]).toContain("still queued");
    expect(markup).not.toContain("<th>Receiver</th>");
  });

  it("adds the receiver each went to on the operator's list", () => {
    const markup = renderToStaticMarkup(createElement(DeliveryTable, { deliveries, onResend: () => undefined, operator: true }));
    expect(markup).toContain("<th>Receiver</th>");
    expect(markup).toContain("Organisation");
  });
});
