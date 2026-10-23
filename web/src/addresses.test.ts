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
    expect(status.rules).toEqual({ allow: [], deny: ["203.0.113.0/24"], console_allow: ["198.51.100.0/24"] });
    expect(describeAddresses(status.rules)).toBe(
      "Every address may reach the deployment, except 203.0.113.0/24. The console only from 198.51.100.0/24.",
    );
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
