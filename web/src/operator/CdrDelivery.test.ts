import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { OperatorCallRecords } from "./CallRecords";
import { CdrDeliveryPage } from "./CdrDelivery";

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("the operator's CDR pages", () => {
  it("opens on the receiver, the resend-from form and the deliveries of every organisation", () => {
    vi.stubGlobal("fetch", vi.fn(async (_url: string) => new Response("[]", { status: 200 })));
    const markup = renderToStaticMarkup(createElement(CdrDeliveryPage));
    expect(markup).toContain("CDR delivery");
    expect(markup).toContain("Send records again");
    expect(markup).toContain("Ended at or after");
    expect(markup).toContain("Every organisation");
    expect(markup).toContain("Queue them again");
    // Nothing to send again from until a time is given.
    expect(markup).toMatch(/<button[^>]*disabled=""[^>]*>Queue them again/);
  });

  it("lists the records of every organisation, with the organisation to narrow them by", () => {
    vi.stubGlobal("fetch", vi.fn(async (_url: string) => new Response("[]", { status: 200 })));
    const markup = renderToStaticMarkup(createElement(OperatorCallRecords));
    expect(markup).toContain("Call records");
    expect(markup).toContain("Every organisation");
    expect(markup).toContain("Export CSV (0)");
  });
});
