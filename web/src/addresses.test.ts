import { describe, expect, it } from "vitest";
import { ApiError } from "./api/client";
import fixture from "./api/addresses.fixture.json";
import type { AddressStatus } from "./api/types";
import {
  addressesWouldRefuseYou,
  describeAddresses,
  holds,
  parseNetworks,
  proxyFailure,
  rateLimitDraftOf,
  rateLimitOfDraft,
  rateLimitProblem,
  verdictAtConsole,
} from "./addresses";

// Written by the API's own test from what it answered (crates/siphon-pbx-api/tests/api.rs), so a field renamed
// on one side fails here rather than leaving the Addresses card reading nothing.
const status = fixture.status as AddressStatus;
const refused = fixture.refused as { status: number; error: { code: string; message: string } };

describe("the deployment's address rules", () => {
  it("reads the state the server answered", () => {
    expect(status.configured).toBe(true);
    expect(status.console_host).toBe("pbx.test");
    expect(status.your_address).toBe("198.51.100.7");
    expect(status.rules).toEqual({
      allow: [],
      deny: ["203.0.113.0/24"],
      console_allow: ["198.51.100.0/24"],
      rate_limit: { events: 300, window_seconds: 60 },
    });
    expect(describeAddresses(status.rules)).toBe(
      "Every address may reach the deployment, except 203.0.113.0/24. The console only from 198.51.100.0/24. At most 300 requests from one address in any 60 seconds.",
    );
    expect(status.rate_limit_bounds).toEqual({
      min_events: 100,
      max_events: 100000,
      min_events_per_minute: 100,
      min_window_seconds: 1,
      max_window_seconds: 3600,
      ipv6_prefix: 64,
    });
    // The rules the server took are ones the browser also reads as letting the operator in.
    expect(verdictAtConsole(status.rules, status.your_address)).toBe("allowed");
  });

  it("reads lists as typed", () => {
    expect(parseNetworks("192.0.2.0/24, 2001:db8::/32\n192.0.2.0/24  203.0.113.9")).toEqual([
      "192.0.2.0/24",
      "2001:db8::/32",
      "203.0.113.9",
    ]);
    expect(parseNetworks("")).toEqual([]);
  });

  it("knows which networks hold an address, and says when it cannot tell", () => {
    expect(holds("192.0.2.0/24", "192.0.2.10")).toBe(true);
    expect(holds("192.0.2.0/24", "198.51.100.10")).toBe(false);
    expect(holds("192.0.2.10", "192.0.2.10")).toBe(true);
    expect(holds("2001:db8::/32", "2001:db8:1::5")).toBe(true);
    expect(holds("2001:db8::/32", "2001:db9::5")).toBe(false);
    // Another family never holds it.
    expect(holds("192.0.2.0/24", "2001:db8::1")).toBe(false);
    expect(holds("pbx.example.com", "192.0.2.10")).toBeNull();
  });

  it("says when rules would shut you out of the console, as the server does", () => {
    const you = "198.51.100.7";
    for (const shuttingOut of [
      { allow: [], deny: ["198.51.100.0/24"], console_allow: [] },
      { allow: ["192.0.2.0/24"], deny: [], console_allow: [] },
      { allow: [], deny: [], console_allow: ["192.0.2.10"] },
    ]) {
      expect(verdictAtConsole(shuttingOut, you)).toBe("refused");
    }
    // The control: the same lists naming your address let you in.
    expect(verdictAtConsole({ allow: ["198.51.100.0/24"], deny: [], console_allow: [you] }, you)).toBe("allowed");
    expect(verdictAtConsole({ allow: [], deny: ["nonsense"], console_allow: [] }, you)).toBeNull();
  });

  it("tells the server's refusal of rules that would shut you out from the proxy's", () => {
    expect(refused.status).toBe(409);
    const own = new ApiError(refused.status, refused.error.code, refused.error.message, refused);
    expect(addressesWouldRefuseYou(own)).toBe(true);
    expect(proxyFailure(own)).toBe(false);
    const proxy = new ApiError(502, "proxy_refused", "Caddy refused the configuration", null);
    expect(proxyFailure(proxy)).toBe(true);
    expect(addressesWouldRefuseYou(proxy)).toBe(false);
  });
});

describe("the deployment's rate limit", () => {
  const bounds = status.rate_limit_bounds;

  it("refuses a limit the console could not live under, as the server does, and takes the floor", () => {
    for (const tooLow of [
      { events: 99, window_seconds: 60 },
      { events: 1, window_seconds: 1 },
      // Enough in the window, too few a minute.
      { events: 100, window_seconds: 61 },
      { events: 1000, window_seconds: 3600 },
    ]) {
      expect(rateLimitProblem(tooLow, bounds), JSON.stringify(tooLow)).toMatch(/^At least/);
    }
    // The positive control: the floor, and the floor's rate over the longest window.
    for (const taken of [
      { events: 100, window_seconds: 60 },
      { events: 100, window_seconds: 1 },
      { events: 6000, window_seconds: 3600 },
    ]) {
      expect(rateLimitProblem(taken, bounds), JSON.stringify(taken)).toBeNull();
    }
    expect(rateLimitProblem({ events: 100, window_seconds: 0 }, bounds)).toMatch(/window/);
    expect(rateLimitProblem({ events: 100001, window_seconds: 60 }, bounds)).toMatch(/^At most/);
  });

  it("reads the form, off or as typed", () => {
    const draft = rateLimitDraftOf(status.rules.rate_limit, bounds);
    expect(draft).toEqual({ on: true, events: "300", windowSeconds: "60" });
    expect(rateLimitOfDraft(draft)).toEqual({ events: 300, window_seconds: 60 });
    // No limit stored: the form starts off, at the floor.
    const off = rateLimitDraftOf(null, bounds);
    expect(off).toEqual({ on: false, events: "100", windowSeconds: "60" });
    expect(rateLimitOfDraft(off)).toBeNull();
    // Something that is not a whole number is named, not sent as one.
    const typo = rateLimitOfDraft({ on: true, events: "1e3", windowSeconds: "60" });
    expect(rateLimitProblem(typo!, bounds)).toBe("Requests and seconds are whole numbers.");
  });

  it("says a limit alone refuses nobody", () => {
    expect(describeAddresses({ allow: [], deny: [], console_allow: [], rate_limit: { events: 100, window_seconds: 1 } })).toBe(
      "Every address may reach this deployment and its console. At most 100 requests from one address in any second.",
    );
    expect(describeAddresses({ allow: [], deny: [], console_allow: [], rate_limit: null })).toBe(
      "No rules: every address may reach this deployment and its console, as often as it likes.",
    );
  });
});
