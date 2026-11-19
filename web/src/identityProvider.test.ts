import { describe, expect, it } from "vitest";
import type { IdentityProvider } from "./api/types";
import { type Draft, GROUPS_NOTE, changed, draftFrom, methodsNote, problem, providerConfigured, settingsFrom, splitGroups, waysIn } from "./identityProvider";

const ALL = { password: true, passkey: true, oidc: true };

const saved: IdentityProvider = {
  issuer: "https://idp.example.com",
  client_id: "pbx",
  has_client_secret: true,
  methods: ALL,
  auto_create_users: true,
  groups_claim: "roles",
  admin_groups: ["Admins"],
  group_mappings: [{ idp_group: "Desk", permission_group_id: "g1" }],
  created_at: "2026-11-01T09:00:00Z",
  updated_at: "2026-11-01T09:00:00Z",
};

describe("the form for an identity provider", () => {
  it("starts blank and keeping every way in when there is none, and as saved when there is", () => {
    expect(draftFrom(null)).toMatchObject({ issuer: "", methods: ALL, autoCreate: false, groupsClaim: "groups", mappings: [] });
    expect(draftFrom(saved)).toMatchObject({ issuer: saved.issuer, methods: ALL, groupsClaim: "roles", adminGroups: "Admins" });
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
      methods: ALL,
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
    expect(changed({ ...draftFrom(saved), methods: { password: false, passkey: false, oidc: true } }, saved)).toBe(true);
    expect(changed({ ...draftFrom(saved), adminGroups: "Admins\nOwners" }, saved)).toBe(true);
    expect(changed({ ...draftFrom(saved), mappings: [] }, saved)).toBe(true);
    expect(changed({ ...draftFrom(saved), secret: "x" }, saved)).toBe(true);
    expect(changed({ ...draftFrom(saved), removeSecret: true }, saved)).toBe(true);
  });
});

describe("the three ways to sign in", () => {
  const only = (way: "password" | "passkey" | "oidc") => ({ password: false, passkey: false, oidc: false, [way]: true });

  it("takes each switch on its own, so a passkey and the provider need no password", () => {
    const draft = { ...draftFrom(saved), methods: { password: false, passkey: true, oidc: true } };
    expect(settingsFrom(draft).methods).toEqual({ password: false, passkey: true, oidc: true });
    expect(problem(draft)).toBeNull();
    // The positive control: each of the three alone is accepted too.
    for (const way of ["password", "passkey", "oidc"] as const) {
      expect(problem({ ...draftFrom(saved), methods: only(way) })).toBeNull();
    }
  });

  it("cannot be saved with every switch off", () => {
    const none = { ...draftFrom(saved), methods: { password: false, passkey: false, oidc: false } };
    expect(problem(none)).toContain("at least one way");
    expect(methodsNote(none.methods).tone).toBe("warn");
  });

  it("counts the provider's switch only where a provider is configured", () => {
    const blank = draftFrom(null);
    expect(providerConfigured(blank)).toBe(false);
    expect(waysIn(blank).oidc).toBe(false);
    expect(providerConfigured(draftFrom(saved))).toBe(true);
    expect(waysIn(draftFrom(saved)).oidc).toBe(true);
    // With only the provider ticked and none configured, nothing is left on.
    expect(problem({ ...blank, methods: only("oidc") })).toContain("at least one way");
  });

  it("notices a change of one switch only", () => {
    expect(changed({ ...draftFrom(saved), methods: { ...ALL, passkey: false } }, saved)).toBe(true);
    expect(changed({ ...draftFrom(saved), methods: { ...ALL } }, saved)).toBe(false);
  });
});

describe("what is said about the ways in", () => {
  it("warns about being locked out for the provider alone, and only for it", () => {
    const alone = methodsNote({ password: false, passkey: false, oidc: true });
    expect(alone.tone).toBe("warn");
    expect(alone.text).toContain("nobody can sign in");
    expect(methodsNote(ALL).tone).toBe("info");
    expect(methodsNote(ALL).text).toContain("Recommended");
    expect(methodsNote({ password: true, passkey: true, oidc: false }).text).not.toContain("nobody can sign in");
    expect(methodsNote({ password: false, passkey: true, oidc: true }).tone).toBe("info");
  });

  it("describes what a sign-in takes back as only what the provider gave", () => {
    expect(GROUPS_NOTE).toContain("Only what the provider gave is taken back");
    expect(GROUPS_NOTE).toContain("by hand");
  });
});
