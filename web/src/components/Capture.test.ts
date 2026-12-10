// The call-quality card on the capture page.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { Quality } from "../api/types";
import { CallQuality, roundTripText } from "./Capture";

const quality: Quality = {
  reports: 2,
  worst_loss_percent: 0,
  mean_loss_percent: 0,
  worst_jitter_ms: 20,
  mean_jitter_ms: 20,
  round_trip_ms: null,
  mos: 4.4,
};

describe("round trip", () => {
  it("shows a measured round trip in whole milliseconds", () => {
    expect(roundTripText(187.5)).toBe("188 ms");
    expect(roundTripText(0)).toBe("0 ms");
  });

  it("says the round trip is unknown rather than showing a number when none was measured", () => {
    const text = roundTripText(null);
    expect(text.startsWith("unknown")).toBe(true);
    expect(text).not.toMatch(/\d/);
  });

  it("is unknown on the card when the API sent null, and a number when it sent one", () => {
    const unknown = renderToStaticMarkup(createElement(CallQuality, { quality }));
    expect(unknown).toContain("unknown");
    const measured = renderToStaticMarkup(createElement(CallQuality, { quality: { ...quality, round_trip_ms: 187.5 } }));
    expect(measured).toContain("188 ms");
    expect(measured).not.toContain("unknown (no sender");
  });
});
