import { describe, expect, it } from "vitest";
import type { OrganisationUser } from "../api/types";
import { providerNotes } from "./Users";

const sam: OrganisationUser = {
  id: "u1",
  name: "Sam Carter",
  email: "sam@example.com",
  role: "member",
  extensions: [],
  created_at: "2026-09-29T09:00:00Z",
  identity_provider: false,
  admin_from_identity_provider: false,
  identity_provider_groups: [],
  spoken_language: null,
  second_factor: false,
  passkeys: 0,
};

describe("what the identity provider owns of a person", () => {
  it("is nothing for somebody who signs in with a password and was set up by hand", () => {
    expect(providerNotes(sam)).toEqual([]);
  });

  it("says a linked person signs in through the provider, without claiming their role or groups", () => {
    expect(providerNotes({ ...sam, identity_provider: true })).toEqual(["Signs in through your identity provider"]);
  });

  it("says an administrator the provider made is taken back by the next sign-in, and which groups it set", () => {
    const notes = providerNotes({
      ...sam,
      role: "admin",
      identity_provider: true,
      admin_from_identity_provider: true,
      identity_provider_groups: ["Desk", "Editors"],
    });
    expect(notes).toHaveLength(3);
    expect(notes[1]).toContain("Administrator from your identity provider");
    expect(notes[1]).toContain("takes it back");
    expect(notes[2]).toContain("Desk, Editors");
  });

  it("leaves an administrator made by hand alone, even for somebody linked to the provider", () => {
    const notes = providerNotes({ ...sam, role: "admin", identity_provider: true });
    expect(notes.join(" ")).not.toContain("Administrator from");
  });
});
