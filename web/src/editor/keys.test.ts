import { describe, expect, it } from "vitest";
import { parseKeys } from "./SimulationPanel";

describe("scripted key presses", () => {
  it("reads keys with their times, and spaces out the ones without", () => {
    expect(parseKeys("1@2s, 0@4.5")).toEqual([
      { key: "1", at_ms: 2000 },
      { key: "0", at_ms: 4500 },
    ]);
    expect(parseKeys("1 2")).toEqual([
      { key: "1", at_ms: 1000 },
      { key: "2", at_ms: 2000 },
    ]);
    expect(parseKeys("#@1.25")).toEqual([{ key: "#", at_ms: 1250 }]);
  });

  it("ignores anything that is not a key", () => {
    expect(parseKeys("")).toEqual([]);
    expect(parseKeys("hello, 5")).toEqual([{ key: "5", at_ms: 1000 }]);
  });

  it("puts the presses in time order", () => {
    expect(parseKeys("2@9, 1@3").map((press) => press.key)).toEqual(["1", "2"]);
  });
});
