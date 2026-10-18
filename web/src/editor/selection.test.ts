import { describe, expect, it } from "vitest";
import { afterCableChanges, afterBlockChanges, NOTHING_SELECTED } from "./selection";

describe("what is selected on the canvas", () => {
  it("selects a clicked cable and lets go of the block, so Delete cannot take the block with it", () => {
    // What React Flow reports for a click on a cable while a block is selected: the cable selected,
    // then every block let go of.
    let selection = afterBlockChanges(NOTHING_SELECTED, [{ id: "hours", type: "select", selected: true }]);
    expect(selection).toEqual({ block: "hours", cable: null });
    selection = afterCableChanges(selection, [{ id: "hours:inside", type: "select", selected: true }]);
    expect(selection).toEqual({ block: null, cable: "hours:inside" });
    selection = afterBlockChanges(selection, [{ id: "hours", type: "select", selected: false }]);
    expect(selection).toEqual({ block: null, cable: "hours:inside" });
  });

  it("lets go of a block React Flow reports as no longer selected", () => {
    const selection = afterBlockChanges({ block: "hours", cable: null }, [{ id: "hours", type: "select", selected: false }]);
    expect(selection).toEqual(NOTHING_SELECTED);
  });

  it("keeps the selected block when another block is let go of", () => {
    const selection = afterBlockChanges({ block: "hours", cable: null }, [{ id: "bye", type: "select", selected: false }]);
    expect(selection).toEqual({ block: "hours", cable: null });
  });

  it("selects a clicked block and lets go of the cable", () => {
    const selection = afterBlockChanges({ block: null, cable: "hours:inside" }, [{ id: "bye", type: "select", selected: true }]);
    expect(selection).toEqual({ block: "bye", cable: null });
  });

  it("lets go of a cable that is let go of or removed, and only that one", () => {
    const selected = { block: null, cable: "hours:inside" };
    expect(afterCableChanges(selected, [{ id: "hours:inside", type: "select", selected: false }])).toEqual(NOTHING_SELECTED);
    expect(afterCableChanges(selected, [{ id: "hours:inside", type: "remove" }])).toEqual(NOTHING_SELECTED);
    expect(afterCableChanges(selected, [{ id: "hours:outside", type: "select", selected: false }])).toEqual(selected);
  });

  it("forgets a removed block", () => {
    expect(afterBlockChanges({ block: "hours", cable: null }, [{ id: "hours", type: "remove" }])).toEqual(NOTHING_SELECTED);
  });

  it("hands back the same selection when nothing about it changed, so React has nothing to redraw", () => {
    const selection = { block: "hours", cable: null };
    expect(afterBlockChanges(selection, [{ id: "hours", type: "position", position: { x: 1, y: 2 } }])).toBe(selection);
    expect(afterCableChanges(selection, [])).toBe(selection);
  });
});
