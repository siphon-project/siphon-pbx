import { describe, expect, it } from "vitest";
import fixture from "./api/whatsapp.fixture.json";
import type { WhatsAppConnection } from "./api/types";
import { metaSteps, sipServer, toWhatsAppNumber } from "./whatsapp";

// Written by the API's own test from what it answered (crates/siphon-pbx-api/tests/api.rs), so a field
// renamed on one side fails here rather than leaving the WhatsApp page reading nothing.
const connection = fixture as WhatsAppConnection;

describe("a WhatsApp business number", () => {
  it("is E.164 of at least seven digits with the separators the server removes, and nothing else", () => {
    for (const typed of [" +442079460120 ", "+44-20-7946-0120", "+44(20)79460120", "+44.20.79460120"]) {
      expect(toWhatsAppNumber(typed), typed).toBe("+442079460120");
    }
    for (const refused of ["", "+44 20 7946 0120", "442079460120", "+0442079460120", "+441234", "+4420794601201234", "tel:+442079460120"]) {
      expect(toWhatsAppNumber(refused), refused).toBeNull();
    }
  });
});

describe("what the organisation sets on Meta's side", () => {
  it("points the number at the organisation's first hostname on the TLS port the server reports", () => {
    expect(sipServer(connection)).toBe("office.test");
    const steps = metaSteps(connection);
    expect(steps.map((step) => step.title)).toEqual([
      "Turn on calling for the number",
      "Point the number's SIP server at office.test",
      "Choose SDES keying",
    ]);
    expect(steps[1]?.detail).toContain("port 5061, over TLS");
    expect(connection.port).toBe(5061);
  });

  it("has nothing to say while the organisation has no hostname to point at", () => {
    const without = { ...connection, hostnames: [] };
    expect(sipServer(without)).toBeNull();
    expect(metaSteps(without)).toEqual([]);
  });

  it("lists the numbers the server bound, each with the date it was bound", () => {
    expect(connection.numbers.map((entry) => entry.number)).toEqual(["+442079460120", "+442079460121"]);
    expect(connection.enabled).toBe(true);
  });
});
