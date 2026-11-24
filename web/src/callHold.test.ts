import { describe, expect, it } from "vitest";

import fixture from "./api/call-holds.fixture.json";
import type { CallHold, CallRecord } from "./api/types";
import { holdControl } from "./callHold";

// Written by the API's own test from what it answered (crates/siphon-pbx-api/tests/api.rs), so a field renamed
// on one side fails here rather than leaving the Calls page showing no hold.
const [open, ours, theirs] = fixture.calls as unknown as CallRecord[];
const response = fixture.hold_response as CallHold;
const administrator = { member: false, viewing: false };

describe("the hold control on a call", () => {
  it("reads the holder the API emitted", () => {
    expect([open!.legal_hold, ours!.legal_hold, theirs!.legal_hold]).toEqual([null, "organisation", "operator"]);
    expect(response.legal_hold).toBe("organisation");
  });

  it("offers an administrator to hold a free call and to release their own hold", () => {
    expect(holdControl(open!.legal_hold, administrator)).toEqual({ badge: null, action: "hold", note: null });
    expect(holdControl(ours!.legal_hold, administrator)).toEqual({ badge: "legal hold", action: "release", note: null });
  });

  it("offers no release of the operator's hold, and says why", () => {
    const control = holdControl(theirs!.legal_hold, administrator);
    expect(control.badge).toBe("held by the operator");
    expect(control.action).toBeNull();
    expect(control.note).toMatch(/only the operator can lift it/);
  });

  it("shows a member the badge and nothing to press", () => {
    expect(holdControl("organisation", { member: true, viewing: false })).toEqual({
      badge: "legal hold",
      action: null,
      note: null,
    });
    expect(holdControl(null, { member: true, viewing: false }).action).toBeNull();
  });

  it("offers an operator acting as the organisation no button either way, and a reason where it is held", () => {
    const viewing = { member: false, viewing: true };
    expect(holdControl(null, viewing)).toEqual({ badge: null, action: null, note: null });
    const held = holdControl("organisation", viewing);
    expect(held.action).toBeNull();
    expect(held.note).toMatch(/Not while acting as this organisation/);
  });
});
