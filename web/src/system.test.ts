import { describe, expect, it } from "vitest";
import {
  branchTone,
  callTone,
  count,
  levelTone,
  line,
  logTime,
  metricAt,
  metricsAreUninitialised,
  peak,
  permille,
  polyline,
  rate,
  readingState,
  remaining,
  uptime,
  valueAt,
} from "./system";
import type { Point } from "./api/types";

/** siphon-sip's snapshot, trimmed to the shapes that matter, with its nulls where it really puts them: a
 *  subsystem this deployment does not run is null rather than zero, and `sip.connections` is a map of
 *  floating-point counts by transport while every other by-label map holds integers. */
const SNAPSHOT = {
  version: "1.11.1",
  instance_id: "siphon-pbx",
  uptime_seconds: 4321,
  sip: {
    dialogs_active: 3,
    b2bua_calls_active: 1,
    transactions_active: 0,
    connections: { udp: 2.0, tls: 7.0 },
    handshakes_in_flight: 0,
  },
  traffic: { requests_in: { INVITE: 12, REGISTER: 40 } },
  // Not configured on this deployment, and null rather than zero on purpose.
  diameter: null,
  rtpengine: { instances_up: 1 },
  capture: null,
  log_tail: { streams: 0, dropped_total: 0, retained_warnings: 2 },
  security: { banned_ips: 0, handshake_failures: 4 },
};

describe("which of the three states a reading is in", () => {
  it("tells a component nobody configured from one that did not answer and from a real value", () => {
    expect(readingState({ configured: false, unavailable: null, value: null })).toBe("not-configured");
    expect(readingState({ configured: true, unavailable: "it timed out", value: null })).toBe(
      "unavailable",
    );
    expect(readingState({ configured: true, unavailable: null, value: 7 })).toBe("read");
  });

  it("does not read an absent value on an unconfigured component as a failure", () => {
    // The order matters: a component nobody configured is not down, so it must never be drawn as one.
    expect(readingState({ configured: false, unavailable: null, value: null })).not.toBe("unavailable");
  });

  it("treats a configured component with no value and no reason as unavailable rather than as read", () => {
    // Belt and braces: if the API ever answered this way, the view must not fall through to rendering a
    // value it does not have.
    expect(readingState({ configured: true, unavailable: null, value: null })).toBe("unavailable");
  });

  it("reads a value that is legitimately falsy as read", () => {
    // `false` and `0` are measurements. A truthiness check here would report them as unavailable, which is
    // the exact mistake this whole shape exists to prevent.
    expect(readingState({ configured: true, unavailable: null, value: false })).toBe("read");
    expect(readingState({ configured: true, unavailable: null, value: 0 })).toBe("read");
  });
});

describe("reading a number out of siphon-sip's snapshot", () => {
  it("finds a number by its dotted path", () => {
    expect(metricAt(SNAPSHOT, "uptime_seconds")).toBe(4321);
    expect(metricAt(SNAPSHOT, "sip.dialogs_active")).toBe(3);
    // A genuine zero is a zero, which is what makes the nulls below mean something.
    expect(metricAt(SNAPSHOT, "sip.transactions_active")).toBe(0);
  });

  it("never turns a null or a missing key into a zero", () => {
    // The whole point. siphon-sip writes null for a subsystem this deployment does not run, so that an
    // idle subsystem and an absent one are different answers.
    expect(metricAt(SNAPSHOT, "diameter")).toBeNull();
    expect(metricAt(SNAPSHOT, "diameter.requests")).toBeNull();
    expect(metricAt(SNAPSHOT, "capture.messages_total")).toBeNull();
    expect(metricAt(SNAPSHOT, "sip.nothing_called_this")).toBeNull();
    expect(metricAt(SNAPSHOT, "")).toBeNull();
    expect(metricAt(null, "sip.dialogs_active")).toBeNull();
  });

  it("refuses a value that is not a finite number rather than coercing it", () => {
    expect(metricAt({ a: "12" }, "a")).toBeNull();
    expect(metricAt({ a: {} }, "a")).toBeNull();
    expect(metricAt({ a: [] }, "a")).toBeNull();
    expect(metricAt({ a: true }, "a")).toBeNull();
    expect(metricAt({ a: Number.NaN }, "a")).toBeNull();
    expect(metricAt({ a: Number.POSITIVE_INFINITY }, "a")).toBeNull();
    // The positive control beside them: a real number is read, so the nulls above are the values and not
    // the lookup being broken.
    expect(metricAt({ a: 1.5 }, "a")).toBe(1.5);
  });

  it("reads a by-label map whole, including the floating-point one", () => {
    // `sip.connections` is a gauge vector, so its values arrive as floats while every other by-label map
    // holds integers. Read as a value rather than as a number, so neither is rounded on the way in.
    expect(valueAt(SNAPSHOT, "sip.connections")).toEqual({ udp: 2, tls: 7 });
    expect(valueAt(SNAPSHOT, "traffic.requests_in")).toEqual({ INVITE: 12, REGISTER: 40 });
    expect(valueAt(SNAPSHOT, "capture")).toBeNull();
    expect(valueAt(SNAPSHOT, "nothing.here")).toBeNull();
  });

  it("tells siphon-sip's degraded snapshot from its full one", () => {
    expect(metricsAreUninitialised({ version: "1.11.1", metrics: "uninitialized" })).toBe(true);
    expect(metricsAreUninitialised(SNAPSHOT)).toBe(false);
    expect(metricsAreUninitialised(null)).toBe(false);
  });
});

describe("printing a value", () => {
  it("prints an em dash where nothing was measured, and never a zero", () => {
    expect(count(null)).toBe("—");
    expect(count(0)).toBe("0");
    expect(count(1234)).toBe("1,234");
    expect(permille(null)).toBe("—");
    expect(permille(0)).toBe("0.0%");
    expect(permille(325)).toBe("32.5%");
    expect(rate(null)).toBe("—");
    expect(rate(0)).toBe("0.00");
    expect(rate(0.25)).toBe("0.25");
    expect(rate(1250)).toBe("1,250");
  });

  it("prints an uptime in the two largest units that say anything", () => {
    expect(uptime(null)).toBe("—");
    expect(uptime(-1)).toBe("—");
    expect(uptime(9)).toBe("9s");
    expect(uptime(125)).toBe("2m 5s");
    expect(uptime(4321)).toBe("1h 12m");
    expect(uptime(90061)).toBe("1d 1h");
  });

  it("prints how long a ban has left", () => {
    expect(remaining(0)).toBe("expiring");
    expect(remaining(-5)).toBe("expiring");
    expect(remaining(30)).toBe("30s left");
    expect(remaining(120)).toBe("2m left");
    expect(remaining(5400)).toBe("1h 30m left");
  });

  it("prints a log record's time in the browser's own zone", () => {
    // A log is read against the clock on the wall, so this is deliberately not the organisation's zone.
    expect(logTime(0)).toMatch(/^\d{2}:\d{2}:\d{2}$/);
  });
});

describe("the tone a value is drawn in", () => {
  it("draws an error apart from a warning and from everything else", () => {
    expect(levelTone("ERROR")).toBe("crit");
    expect(levelTone("error")).toBe("crit");
    expect(levelTone("WARN")).toBe("warn");
    expect(levelTone("INFO")).toBe("idle");
    expect(levelTone("DEBUG")).toBe("idle");
    expect(levelTone("something else")).toBe("idle");
  });

  it("does not round a branch whose status siphon-sip could not tell us into a failure", () => {
    expect(branchTone("answered")).toBe("ok");
    expect(branchTone("failed")).toBe("crit");
    expect(branchTone("cancelled")).toBe("warn");
    expect(branchTone("ringing")).toBe("live");
    expect(branchTone("trying")).toBe("live");
    // `unknown` is siphon-sip saying its status vector was shorter than its branch list. It is not a
    // failure and must not be drawn as one.
    expect(branchTone("unknown")).toBe("idle");
    expect(branchTone("")).toBe("idle");
  });

  it("draws a call that is up apart from one that has ended", () => {
    expect(callTone("answered")).toBe("ok");
    expect(callTone("terminated")).toBe("idle");
    expect(callTone("ringing")).toBe("live");
    expect(callTone("calling")).toBe("live");
  });
});

/** A series with `values` at one-minute steps, where a null is a gap Prometheus reported. */
function series(values: (number | null)[]): Point[] {
  return values.map((value, index) => ({ at: 1_759_000_000 + index * 60, value }));
}

describe("laying a series out as a line", () => {
  it("scales from zero to the largest value, so the distance from zero is what is read", () => {
    const laid = line(series([0, 5, 10]), 100, 40);
    expect(laid.ceiling).toBe(10);
    expect(laid.measured).toBe(3);
    // Oldest on the left; the largest value at the top of the box and zero along the bottom. Compared as
    // whole arrays rather than by index, so the shape of the answer is asserted and not one element of it.
    expect(laid.stretches.map((stretch) => stretch.points)).toEqual([
      [
        { x: 0, y: 40 },
        { x: 50, y: 20 },
        { x: 100, y: 0 },
      ],
    ]);
  });

  it("breaks the line at a gap instead of joining across it", () => {
    // Joining would draw a straight run between two measurements with nothing measured in between, which
    // is a claim about a period nobody sampled.
    const laid = line(series([1, null, 1]), 100, 40);
    expect(laid.stretches.map((stretch) => stretch.points)).toEqual([
      [{ x: 0, y: 0 }],
      [{ x: 100, y: 0 }],
    ]);
    expect(laid.measured).toBe(2);
  });

  it("says nothing was measured rather than drawing a flat line at zero", () => {
    const laid = line(series([null, null, null]), 100, 40);
    expect(laid.measured).toBe(0);
    expect(laid.stretches).toHaveLength(0);
    // The positive control: a series of real zeros DOES draw, along the bottom, because a measured zero is
    // a measurement. That is the difference this whole file exists to keep.
    const zeros = line(series([0, 0, 0]), 100, 40);
    expect(zeros.measured).toBe(3);
    expect(zeros.stretches).toHaveLength(1);
    expect(zeros.stretches.flatMap((stretch) => stretch.points).every((point) => point.y === 40)).toBe(
      true,
    );
  });

  it("never divides by nothing when every value is zero", () => {
    const laid = line(series([0, 0]), 100, 40);
    expect(laid.ceiling).toBe(1);
    expect(
      laid.stretches.flatMap((stretch) => stretch.points).every((point) => Number.isFinite(point.y)),
    ).toBe(true);
  });

  it("copes with one point and with none", () => {
    const one = line(series([3]), 100, 40);
    expect(one.stretches.map((stretch) => stretch.points)).toEqual([[{ x: 0, y: 0 }]]);
    expect(line([], 100, 40)).toEqual({ stretches: [], ceiling: 1, measured: 0 });
  });

  it("gives a single measurement a second point so it is visible at all", () => {
    // A `polyline` of one point draws nothing, so a window with one sample in it would look empty.
    expect(polyline({ points: [{ x: 10, y: 20 }] })).toBe("10,20 10.75,20");
    expect(polyline({ points: [{ x: 0, y: 1 }, { x: 2, y: 3 }] })).toBe("0,1 2,3");
  });

  it("finds the peak, and says there is none when nothing was measured", () => {
    expect(peak(series([1, 9, 4]))).toBe(9);
    expect(peak(series([0, 0]))).toBe(0);
    expect(peak(series([null, null]))).toBeNull();
    expect(peak([])).toBeNull();
  });
});
