import { describe, expect, it } from "vitest";
import type { IdentityProvider } from "./api/types";
import { type Draft, GROUPS_NOTE, changed, draftFrom, methodsNote, problem, settingsFrom, splitGroups } from "./identityProvider";

const saved: IdentityProvider = {
  issuer: "https://idp.example.com",
  client_id: "pbx",
  has_client_secret: true,
  methods: "all",
  auto_create_users: true,
  groups_claim: "roles",
  admin_groups: ["Admins"],
  group_mappings: [{ idp_group: "Desk", permission_group_id: "g1" }],
  created_at: "2026-11-01T09:00:00Z",
  updated_at: "2026-11-01T09:00:00Z",
};

describe("the form for an identity provider", () => {
  it("starts blank and keeping every way in when there is none, and as saved when there is", () => {
    expect(draftFrom(null)).toMatchObject({ issuer: "", methods: "all", autoCreate: false, groupsClaim: "groups", mappings: [] });
    expect(draftFrom(saved)).toMatchObject({ issuer: saved.issuer, methods: "all", groupsClaim: "roles", adminGroups: "Admins" });
  });

  it("keeps the stored secret unless one is typed, replaces it with one, and removes it only when asked", () => {
    const draft = draftFrom(saved);
    expect("client_secret" in settingsFrom(draft)).toBe(false);
    expect(settingsFrom({ ...draft, secret: " s3cret " }).client_secret).toBe("s3cret");
    expect(settingsFrom({ ...draft, removeSecret: true }).client_secret).toBeNull();
    // A typed secret wins over asking to remove it.
    expect(settingsFrom({ ...draft, secret: "new", removeSecret: true }).client_secret).toBe("new");
  });

  it("saves trimmed text, a default groups claim and each group once", () => {
    const draft: Draft = {
      ...draftFrom(null),
      issuer: " https://idp.example.com ",
      clientId: " pbx ",
      groupsClaim: "  ",
      adminGroups: "Admins, Owners\n\n Admins ",
      mappings: [
        { idp_group: " Desk ", permission_group_id: "g1" },
        { idp_group: "Desk", permission_group_id: "g1" },
        { idp_group: "Desk", permission_group_id: "g2" },
        { idp_group: "", permission_group_id: "" },
      ],
    };
    expect(settingsFrom(draft)).toEqual({
      issuer: "https://idp.example.com",
      client_id: "pbx",
      methods: "all",
      auto_create_users: false,
      groups_claim: "groups",
      admin_groups: ["Admins", "Owners"],
      group_mappings: [
        { idp_group: "Desk", permission_group_id: "g1" },
        { idp_group: "Desk", permission_group_id: "g2" },
      ],
    });
    expect(splitGroups("a,b\nc")).toEqual(["a", "b", "c"]);
  });

  it("cannot be saved without an issuer, a client ID or a whole mapping, and can be with them", () => {
    const ready = draftFrom(saved);
    expect(problem(ready)).toBeNull();
    expect(problem({ ...ready, issuer: " " })).toContain("issuer");
    expect(problem({ ...ready, clientId: "" })).toContain("client ID");
    expect(problem({ ...ready, mappings: [{ idp_group: "Desk", permission_group_id: "" }] })).toContain("both");
    expect(problem({ ...ready, mappings: [{ idp_group: "", permission_group_id: "g1" }] })).toContain("both");
    expect(problem({ ...ready, mappings: [{ idp_group: "", permission_group_id: "" }] })).toBeNull();
  });

  it("says there is nothing to save until something differs, or a secret is typed", () => {
    expect(changed(draftFrom(saved), saved)).toBe(false);
    expect(changed(draftFrom(null), null)).toBe(true);
    expect(changed({ ...draftFrom(saved), methods: "oidc" }, saved)).toBe(true);
    expect(changed({ ...draftFrom(saved), adminGroups: "Admins\nOwners" }, saved)).toBe(true);
    expect(changed({ ...draftFrom(saved), mappings: [] }, saved)).toBe(true);
    expect(changed({ ...draftFrom(saved), secret: "x" }, saved)).toBe(true);
    expect(changed({ ...draftFrom(saved), removeSecret: true }, saved)).toBe(true);
  });
});

describe("what is said about the ways in", () => {
  it("warns about being locked out for the provider only, and only for it", () => {
    const only = methodsNote("oidc");
    expect(only.tone).toBe("warn");
    expect(only.text).toContain("nobody can sign in");
    expect(only.text).toContain("Keep All");
    expect(methodsNote("all").tone).toBe("info");
    expect(methodsNote("all").text).toContain("Recommended");
    expect(methodsNote("password_and_passkey").tone).toBe("info");
    expect(methodsNote("password_and_passkey").text).not.toContain("nobody can sign in");
  });

  it("describes what a sign-in takes back as only what the provider gave", () => {
    expect(GROUPS_NOTE).toContain("Only what the provider gave is taken back");
    expect(GROUPS_NOTE).toContain("by hand");
  });
});
