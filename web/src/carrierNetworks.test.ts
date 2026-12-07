import { describe, expect, it } from "vitest";
import { exemptWithoutApproval, waitingNetworks } from "./carrierNetworks";

const entry = (network: string, organisation: string, trunk: string) => ({
  network,
  organisation_id: `${organisation}-id`,
  organisation_name: organisation,
  trunk_id: `${trunk}-id`,
  trunk_name: trunk,
});

describe("waitingNetworks", () => {
  it("groups the trunks that name one network under it, in the order listed", () => {
    expect(
      waitingNetworks([
        entry("198.51.0.0/16", "Office", "Carrier"),
        entry("2001:db8::/32", "Office", "Carrier"),
        entry("198.51.0.0/16", "Shop", "Shared carrier"),
      ]),
    ).toEqual([
      {
        network: "198.51.0.0/16",
        trunks: [
          { organisation: "Office", trunk: "Carrier" },
          { organisation: "Shop", trunk: "Shared carrier" },
        ],
      },
      { network: "2001:db8::/32", trunks: [{ organisation: "Office", trunk: "Carrier" }] },
    ]);
  });

  it("is empty with nothing waiting", () => {
    expect(waitingNetworks([])).toEqual([]);
  });
});

describe("exemptWithoutApproval", () => {
  it("names both prefixes the server sent", () => {
    expect(exemptWithoutApproval(24, 48)).toBe(
      "An IPv4 /24 or an IPv6 /48, or narrower, is exempt as the organisation entered it.",
    );
  });
});
