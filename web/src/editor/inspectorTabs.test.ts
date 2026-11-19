import { describe, expect, it } from "vitest";
import { inspectorTabs } from "./inspectorTabs";

describe("the inspector's tabs", () => {
  it("offers the copilot where the server says it can draft", () => {
    expect(inspectorTabs(true)).toEqual(["block", "flow", "copilot", "history"]);
  });

  it("hides the copilot where no model is set up, and until the server has answered", () => {
    expect(inspectorTabs(false)).toEqual(["block", "flow", "history"]);
    expect(inspectorTabs(null)).toEqual(["block", "flow", "history"]);
  });
});
