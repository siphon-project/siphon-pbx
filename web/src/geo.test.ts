import { describe, expect, it } from "vitest";
import { ApiError } from "./api/client";
import fixture from "./api/geo.fixture.json";
import type { GeoStatus } from "./api/types";
import {
  accessRefusedText,
  available,
  describeDatabase,
  describeGeo,
  ignoredBanner,
  inUse,
  parseAsns,
  parseCountries,
  warningFor,
  wouldRefuseYou,
} from "./geo";

// Written by the API's own test from what it answered (crates/siphon-pbx-api/tests/api.rs), so a field renamed
// on one side fails here rather than leaving the Geo card reading nothing.
const status = fixture.status as GeoStatus;
const refused = fixture.refused as { status: number; error: { code: string; message: string } };

describe("the deployment's geo rules", () => {
  it("reads the state the server answered", () => {
    expect(status.configured).toBe(true);
    expect(available(status)).toBe(true);
    expect(describeDatabase(status.country)).toBe("GeoLite2-Country, built 2026-10-24");
    expect(status.rules.countries.allow).toEqual(["NL"]);
    expect(describeGeo(status.rules)).toBe("Countries: only NL.");
    expect(ignoredBanner(status)).toBeNull();
  });

  it("offers nothing without a database, and says which rules are ignored", () => {
    const none: GeoStatus = { ...status, configured: false, country: { state: "absent" }, asn: { state: "absent" } };
    expect(available(none)).toBe(false);
    expect(ignoredBanner({ ...none, ignored: ["country"] })).toMatch(/country rules are being ignored/);
    // A refused new file with the old one still in use is still a database.
    const refusedFile = { state: "refused" as const, reason: "it does not verify", in_use: { database_type: "GeoLite2-ASN", build_epoch: 0 } };
    expect(inUse(refusedFile)).toBe(true);
    expect(available({ ...none, asn: refusedFile })).toBe(true);
    expect(inUse({ ...refusedFile, in_use: null })).toBe(false);
  });

  it("reads lists as typed and refuses what is not a country or a network", () => {
    expect(parseCountries("nl, DE\nunk nl")).toEqual({ countries: ["NL", "DE", "UNK"] });
    expect(parseCountries("NLD")).toHaveProperty("error");
    expect(parseAsns("64496, AS64497 unk")).toEqual({ asns: [64496, 64497, "UNK"] });
    expect(parseAsns("AS-1")).toHaveProperty("error");
    expect(parseAsns("4294967296")).toHaveProperty("error");
    expect(parseCountries("")).toEqual({ countries: [] });
  });

  it("says what the rules mean, and warns that an allow list refuses UNK", () => {
    const rules = { countries: { allow: ["NL"], deny: [] }, asns: { allow: [], deny: [64511, "UNK" as const] } };
    expect(describeGeo(rules)).toBe("Countries: only NL. Networks: every network, except 64511, UNK.");
    expect(warningFor(rules)).toMatch(/UNK included/);
    // The control: allowing UNK by name, or a deny list alone, refuses nobody else.
    expect(warningFor({ ...rules, countries: { allow: ["NL", "UNK"], deny: [] } })).toBeNull();
    expect(warningFor({ countries: { allow: [], deny: ["RU"] }, asns: { allow: [], deny: [] } })).toBeNull();
  });

  it("tells the server's refusal of rules that would shut you out from any other failure", () => {
    expect(refused.status).toBe(409);
    expect(wouldRefuseYou(new ApiError(refused.status, refused.error.code, refused.error.message, refused))).toBe(true);
    expect(wouldRefuseYou(new ApiError(409, "geo_database_missing", "no database", null))).toBe(false);
  });

  it("says whose rules refuse an address", () => {
    expect(accessRefusedText(true)).toMatch(/operator of this service/);
    expect(accessRefusedText(false)).toMatch(/administrator of the organisation/);
  });
});
