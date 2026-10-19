import { describe, expect, it } from "vitest";
import fixture from "./api/teams.fixture.json";
import type { TeamsConnection, TeamsDeployment } from "./api/types";
import {
  carrierCommand,
  certificateNames,
  customerSteps,
  derivedTrunk,
  numberCommand,
  toTeamsLabel,
  toTeamsNumber,
  voiceRouteCommand,
} from "./teams";

// Written by the API's own test from what it answered (crates/siphon-pbx-api/tests/api.rs), so a field
// renamed on one side fails here rather than leaving the Teams page reading nothing.
const connection = fixture.organisation as TeamsConnection;
const deployment = fixture.operator as TeamsDeployment;

describe("a Teams subdomain label", () => {
  it("is one lower-case DNS label, read as the server reads it", () => {
    expect(toTeamsLabel("office")).toBe("office");
    expect(toTeamsLabel(" Office-2 ")).toBe("office-2");
    expect(toTeamsLabel("7")).toBe("7");
    expect(toTeamsLabel("a".repeat(63))).toBe("a".repeat(63));
    for (const refused of ["", "-office", "office-", "of.fice", "of_fice", "of fice", "kantooré", "a".repeat(64)]) {
      expect(toTeamsLabel(refused), refused).toBeNull();
    }
  });
});

describe("a Teams user's number", () => {
  it("is E.164 with the separators the server removes, and nothing else", () => {
    for (const typed of [" +15550100 ", "+1-555-0100", "+1(555)0100", "+1.555.0100"]) {
      expect(toTeamsNumber(typed), typed).toBe("+15550100");
    }
    for (const refused of ["", "+1 555 0100", "15550100", "+0123", "+1", "+1555010012345678", "tel:+15550100"]) {
      expect(toTeamsNumber(refused), refused).toBeNull();
    }
  });
});

describe("the names and commands Microsoft is given", () => {
  it("makes the derived trunk the label under the base, and nothing without either", () => {
    expect(derivedTrunk("office", "sbc.example.com")).toBe("office.sbc.example.com");
    expect(derivedTrunk(null, "sbc.example.com")).toBeNull();
    expect(derivedTrunk("office", null)).toBeNull();
    // The server's own answer agrees.
    expect(derivedTrunk(connection.label, connection.sbc_fqdn)).toBe(connection.fqdn);
  });

  it("names the base itself on the certificate beside the wildcard, which does not cover it", () => {
    expect(certificateNames("sbc.example.com")).toEqual(["sbc.example.com", "*.sbc.example.com"]);
  });

  it("writes the carrier trunk from the deployment the server reports", () => {
    expect(carrierCommand(deployment)).toBe(
      "New-CSOnlinePSTNGateway -FQDN sbc.example.com -SIPSignalingPort 5068 -ForwardPAI $true",
    );
    expect(carrierCommand({ enabled: false, sbc_fqdn: null, port: 5068 })).toBeNull();
  });

  it("writes the derived trunk into a voice route and a number as a Direct Routing number", () => {
    expect(voiceRouteCommand("office.sbc.example.com")).toBe(
      'Set-CsOnlineVoiceRoute -Identity <route> -OnlinePstnGatewayList @{add="office.sbc.example.com"}',
    );
    expect(numberCommand("+15550101")).toBe(
      "Set-CsPhoneNumberAssignment -Identity <user> -PhoneNumber +15550101 -PhoneNumberType DirectRouting",
    );
  });

  it("gives the customer tenant four steps with the organisation's own values in them", () => {
    const steps = customerSteps(connection);
    expect(steps).toHaveLength(4);
    const text = JSON.stringify(steps);
    expect(text).toContain("office.sbc.example.com");
    expect(text).toContain('@{add=\\"office.sbc.example.com\\"}');
    expect(text).toContain("+15550101");
    // The TXT record is made in the base domain's DNS, which is the operator's.
    expect(steps[0]?.detail).toContain("sbc.example.com");
    expect(steps[0]?.detail).toMatch(/operator/);
    // Not connected: no steps to give, rather than steps with holes in them.
    expect(customerSteps({ ...connection, label: null, fqdn: null })).toEqual([]);
  });
});
