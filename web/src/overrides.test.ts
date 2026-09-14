import { describe, expect, it } from "vitest";
import { overrideName } from "./overrides";

describe("a new override's name", () => {
  it("is Override while no override is called that", () => {
    expect(overrideName([])).toBe("Override");
    expect(overrideName(["Night service", "Override 2"])).toBe("Override");
  });

  it("counts on from 2 when Override is taken", () => {
    expect(overrideName(["Override"])).toBe("Override 2");
    expect(overrideName(["Override 3", "Override", "Override 2"])).toBe("Override 4");
  });

  it("takes the first free number, filling a gap a renamed override left", () => {
    expect(overrideName(["Override", "Override 3"])).toBe("Override 2");
  });

  it("compares names exactly, as the server tells them apart", () => {
    expect(overrideName(["override", "Override "])).toBe("Override");
  });
});
