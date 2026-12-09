import { describe, expect, it } from "vitest";
import { arnaconAddress, toArnaconIdentity } from "./arnacon";
import fixture from "./api/arnacon.fixture.json";
import type { ArnaconConnection, ArnaconDeployment } from "./api/types";

// Written by the API's own test from what it answered (crates/siphon-pbx-api/tests/api.rs), so a field
// renamed on one side fails here rather than leaving the Arnacon page reading nothing.
const connection = fixture.organisation as ArnaconConnection;
const deployment = fixture.operator as ArnaconDeployment;

describe("an Arnacon app identity", () => {
  it("is an ENS-style name or a DID, folded to lower case as the server folds it", () => {
    expect(toArnaconIdentity("alice.example.global")).toBe("alice.example.global");
    expect(toArnaconIdentity("  Alice.Example.GLOBAL ")).toBe("alice.example.global");
    expect(toArnaconIdentity("a.b.global")).toBe("a.b.global");
    expect(toArnaconIdentity("alice.team-1.example.global")).toBe("alice.team-1.example.global");
    expect(toArnaconIdentity("15550100")).toBe("15550100");
    expect(toArnaconIdentity("9".repeat(21))).toBe("9".repeat(21));
    expect(toArnaconIdentity(`${"a".repeat(63)}.example.global`)).toBe(`${"a".repeat(63)}.example.global`);
  });

  it("refuses what the server refuses", () => {
    const refused = [
      "",
      "   ",
      "9".repeat(22),
      "alice.example",
      "alice.global",
      "global",
      "alice.example.globalx",
      "alice.example.global.",
      "alice.example.com",
      "+15550100",
      "1555 0100",
      "alice example.global",
      "alice@example.global",
      "-alice.example.global",
      "alice-.example.global",
      "al_ice.example.global",
      "alice..example.global",
      "kantooré.example.global",
      `${"a".repeat(64)}.example.global`,
      `${"a".repeat(63)}.${"a".repeat(63)}.${"a".repeat(63)}.${"a".repeat(63)}.global`,
    ];
    for (const text of refused) expect(toArnaconIdentity(text), text).toBeNull();
  });

  it("is routed as sip:<identity>@<domain>, and has no address without a domain", () => {
    expect(arnaconAddress("alice.example.global", "apps.example.com")).toBe("sip:alice.example.global@apps.example.com");
    expect(arnaconAddress("alice.example.global", null)).toBeNull();
    // The server's own answer agrees on the domain it names.
    expect(deployment.domain).toBe(connection.domain);
    expect(arnaconAddress(connection.lines[0]?.identity ?? "", connection.domain)).toBe(
      "sip:alice.example.global@apps.example.com",
    );
  });
});
