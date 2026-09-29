// What the System view's pieces render in each of the three states a reading has.
//
// The reason to test this rather than trust it: the failure worth catching is not a crash, it is a panel
// that renders a plausible zero where nothing was measured. That reads as a healthy idle component and is
// indistinguishable from one, so it is the mistake that survives review. Every case below checks the
// absent value is drawn as an absence.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { Point, Reading } from "../api/types";
import { ByLabel, Line, Metric, Reads, State } from "./SystemParts";
import { count, permille } from "../system";

/** `Reads` with a child that says it ran, so what is asserted is which branch the state chose. */
function reads(reading: Reading<number>): string {
  return renderToStaticMarkup(
    createElement(Reads<number>, {
      reading,
      notConfigured: "no address is configured for this component",
      children: (value: number) => createElement("b", null, `value ${value}`),
    }),
  );
}

describe("a component's reading", () => {
  it("says nothing is configured, without saying anything is wrong", () => {
    const markup = reads({ configured: false, unavailable: null, value: null });
    expect(markup).toContain("no address is configured for this component");
    // Drawn as information and not as a fault: a component nobody configured is not a component that is
    // down, and a stack running without the telephony layer is in this state normally.
    expect(markup).toContain("notice info");
    expect(markup).not.toContain("notice warn");
    expect(markup).not.toContain("value");
  });

  it("shows the reason a configured component could not be read, verbatim", () => {
    const markup = reads({
      configured: true,
      unavailable: "siphon-sip refused siphon-pbx's admin token",
      value: null,
    });
    // The reason is the only thing that says whether the component is down, refused the token or answered
    // something unreadable, so it is passed through rather than replaced with a house message.
    expect(markup).toContain("siphon-sip refused siphon-pbx&#x27;s admin token");
    expect(markup).toContain("notice warn");
    expect(markup).not.toContain("value");
  });

  it("renders the value when there is one, including a falsy one", () => {
    expect(reads({ configured: true, unavailable: null, value: 7 })).toContain("value 7");
    // A zero is a measurement. A truthiness check here would report it as unavailable, which is the exact
    // mistake the three-state shape exists to prevent.
    const zero = reads({ configured: true, unavailable: null, value: 0 });
    expect(zero).toContain("value 0");
    expect(zero).not.toContain("notice");
  });

  it("stays quiet for a second reading whose panel has already explained itself", () => {
    const markup = renderToStaticMarkup(
      createElement(Reads<number>, {
        reading: { configured: false, unavailable: null, value: null },
        notConfigured: null,
        children: (value: number) => createElement("b", null, `value ${value}`),
      }),
    );
    // Three notices saying the same thing is worse than one.
    expect(markup).toBe("");
  });
});

describe("one number", () => {
  it("draws an em dash where nothing measured it, and marks it as absent rather than as a number", () => {
    const absent = renderToStaticMarkup(
      createElement(Metric, {
        label: "CPU",
        value: permille(null),
        note: "the engine does not report this",
      }),
    );
    expect(absent).toContain("—");
    // Faint and not monospaced: an absence must not look like a reading. A zero here would be a claim.
    expect(absent).toContain("metric-value faint");
    expect(absent).not.toContain("metric-value mono");
    expect(absent).toContain("the engine does not report this");
    expect(absent).not.toContain("0");
  });

  it("draws a measured zero as a number, which is what makes the em dash mean something", () => {
    const zero = renderToStaticMarkup(
      createElement(Metric, { label: "Dialogs", value: count(0) }),
    );
    expect(zero).toContain(">0<");
    expect(zero).toContain("metric-value mono");
    expect(zero).not.toContain("—");
    expect(zero).not.toContain("faint");
  });
});

describe("a map of counts by label", () => {
  it("tells a map that is absent from one that is empty", () => {
    // Null: siphon-sip has no such gauge on this node.
    expect(renderToStaticMarkup(createElement(ByLabel, { value: null, empty: "none open" }))).toContain(
      "—",
    );
    // Empty: the gauge exists and nothing is in it, which is a measurement and says so in its own words.
    const idle = renderToStaticMarkup(createElement(ByLabel, { value: {}, empty: "none open" }));
    expect(idle).toContain("none open");
    expect(idle).not.toContain("—");
  });

  it("renders each label with its count, sorted, and rounds the floating-point gauge", () => {
    // `sip.connections` arrives as floats because it is a gauge vector, while every other by-label map
    // holds integers. Both have to render as counts.
    const markup = renderToStaticMarkup(
      createElement(ByLabel, { value: { tls: 7.0, udp: 2.0 }, empty: "none open" }),
    );
    expect(markup.indexOf("tls")).toBeLessThan(markup.indexOf("udp"));
    expect(markup).toContain(">7<");
    expect(markup).toContain(">2<");
    expect(markup).not.toContain("7.0");
  });

  it("drops a value that is not a number rather than rendering it", () => {
    const markup = renderToStaticMarkup(
      createElement(ByLabel, { value: { good: 3, bad: "lots" }, empty: "none open" }),
    );
    expect(markup).toContain("good");
    expect(markup).not.toContain("lots");
  });
});

/** A series with `values` at one-minute steps, where a null is a gap Prometheus reported. */
function series(values: (number | null)[]): Point[] {
  return values.map((value, index) => ({ at: 1_759_000_000 + index * 60, value }));
}

describe("one series over a window", () => {
  it("says nothing was measured rather than drawing a line at zero", () => {
    const markup = renderToStaticMarkup(
      createElement(Line, { points: series([null, null]), unit: "per minute", label: "Calls" }),
    );
    expect(markup).toContain("No data for this window");
    expect(markup).toContain("nothing measured");
    // No line at all, because a line along the bottom is a measured floor and this is not one.
    expect(markup).not.toContain("polyline");
  });

  it("draws a series of measured zeros, which is a different answer", () => {
    const markup = renderToStaticMarkup(
      createElement(Line, { points: series([0, 0, 0]), unit: "per minute", label: "Calls" }),
    );
    expect(markup).toContain("polyline");
    expect(markup).not.toContain("No data for this window");
    expect(markup).toContain("peak 0.00 per minute");
  });

  it("breaks the line at a gap, so one series with a hole in it is two strokes", () => {
    const markup = renderToStaticMarkup(
      createElement(Line, { points: series([1, null, 2]), unit: "per second", label: "Requests" }),
    );
    expect(markup.match(/<polyline/g)?.length).toBe(2);
    expect(markup).toContain("peak 2.00 per second");
  });

  it("carries the label and the peak into the accessible name, since the line itself says nothing", () => {
    const markup = renderToStaticMarkup(
      createElement(Line, { points: series([3]), unit: "now", label: "Media sessions" }),
    );
    expect(markup).toContain('aria-label="Media sessions, peak 3.00 now"');
    expect(markup).toContain('role="img"');
  });
});

describe("a state pill", () => {
  it("carries the tone it was given, so the same word is not drawn two ways", () => {
    expect(renderToStaticMarkup(createElement(State, { tone: "ok", children: "ready" }))).toContain(
      "pill ok",
    );
    expect(
      renderToStaticMarkup(createElement(State, { tone: "crit", children: "not ready" })),
    ).toContain("pill crit");
  });
});
