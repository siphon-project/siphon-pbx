// An operator acting as somebody else's organisation, as the app sees it.
//
// The refusals themselves are the API's and are proven there. What is proven here is that the app
// recognises each of them, tells the operator which control is unavailable and why, and offers no control
// at all where it would only ever fail.

import { describe, expect, it } from "vitest";
import { ApiError } from "./api/client";
import type { ViewInfo } from "./api/types";
import { CARVE_OUT_CODES, carveOutOf, minutesLeft, unavailable, whyReadOnly, whyUnavailable } from "./view";

const viewing: ViewInfo = { operator: "Robin Hale", expires_at: "2026-09-29T12:30:00Z" };
const refusal = (code: string) => new ApiError(403, code, "refused", null);

describe("which carve-out an error is", () => {
  it("recognises each code the API refuses with", () => {
    expect(carveOutOf(refusal("destructive_in_a_view"))).toBe("destructive");
    expect(carveOutOf(refusal("secret_in_a_view"))).toBe("secret");
    expect(carveOutOf(refusal("call_content_in_a_view"))).toBe("call-content");
    expect(carveOutOf(refusal("no_account_in_a_view"))).toBe("own-account");
  });

  it("is nothing for any other failure, so an ordinary error is still reported as one", () => {
    expect(carveOutOf(refusal("conflict"))).toBeNull();
    expect(carveOutOf(refusal("unauthorized"))).toBeNull();
    expect(carveOutOf(new Error("the network went away"))).toBeNull();
    expect(carveOutOf(null)).toBeNull();
  });

  it("says something to act on for every one of them, never a bare refusal", () => {
    for (const carveOut of Object.values(CARVE_OUT_CODES)) {
      const why = whyUnavailable(carveOut);
      expect(why.length, carveOut).toBeGreaterThan(20);
      expect(why, carveOut).toMatch(/\.$/);
    }
  });
});

describe("a control an operator may not use", () => {
  it("is disabled and says why, so it does not fail when it is pressed", () => {
    expect(unavailable(viewing, "destructive")).toEqual({
      disabled: true,
      title: whyUnavailable("destructive"),
    });
    expect(unavailable(viewing, "secret").disabled).toBe(true);
    expect(unavailable(viewing, "call-content").disabled).toBe(true);
  });

  it("is left alone for the organisation's own user: this adds nothing to their page", () => {
    expect(unavailable(null, "destructive")).toEqual({});
    expect(unavailable(null, "secret")).toEqual({});
    expect(unavailable(null, "call-content")).toEqual({});
  });
});

describe("how long is left of a session", () => {
  const now = (iso: string) => new Date(iso);

  it("counts whole minutes down to the end", () => {
    expect(minutesLeft(viewing.expires_at, now("2026-09-29T12:00:00Z"))).toBe(30);
    expect(minutesLeft(viewing.expires_at, now("2026-09-29T12:29:01Z"))).toBe(0);
    expect(minutesLeft(viewing.expires_at, now("2026-09-29T12:28:59Z"))).toBe(1);
  });

  it("never goes below zero once it has ended, so the banner cannot read backwards", () => {
    expect(minutesLeft(viewing.expires_at, now("2026-09-29T12:30:00Z"))).toBe(0);
    expect(minutesLeft(viewing.expires_at, now("2026-09-29T23:00:00Z"))).toBe(0);
  });

  it("is zero for an expiry that cannot be read, rather than NaN in the banner", () => {
    expect(minutesLeft("not a time", now("2026-09-29T12:00:00Z"))).toBe(0);
  });
});

describe("a record holding a stored secret", () => {
  it("is read-only to an operator acting as the organisation, and says why", () => {
    const why = whyReadOnly(viewing, true);
    expect(why).toMatch(/stored secret/);
    expect(why).toMatch(/\.$/);
  });

  it("stays editable to an operator when it holds no secret, which is the control for the refusal", () => {
    expect(whyReadOnly(viewing, false)).toBeNull();
  });

  it("stays editable to the organisation's own user, secret or not", () => {
    expect(whyReadOnly(null, true)).toBeNull();
    expect(whyReadOnly(null, false)).toBeNull();
  });
});
