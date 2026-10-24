import { describe, expect, it } from "vitest";
import memberSession from "./api/member-session.fixture.json";
import type { Me } from "./api/types";
import { landingFor, loadsDirectory, navFor, offers, roleOf } from "./nav";

const paths = (role: "admin" | "member") => navFor(role).flatMap((section) => section.entries.map((entry) => entry.to));

describe("what the app offers", () => {
  it("offers a member their voicemail, their calls, their recordings and their account, and nothing else", () => {
    expect(paths("member")).toEqual(["/voicemail", "/calls", "/recordings", "/you"]);
    // Nothing a member is offered counts from the directory, which they never load.
    expect(navFor("member").flatMap((section) => section.entries).some((entry) => entry.count)).toBe(false);
  });

  it("offers an administrator every page, the people among them", () => {
    const admin = paths("admin");
    for (const page of ["/calls", "/recordings", "/flows", "/extensions", "/voicemail", "/users", "/trunks", "/tokens", "/settings"]) {
      expect(admin).toContain(page);
    }
    // Each page once.
    expect(new Set(admin).size).toBe(admin.length);
  });

  it("opens a member on their voicemail and an administrator on the flows", () => {
    expect(landingFor("member")).toBe("/voicemail");
    expect(landingFor("admin")).toBe("/flows");
    expect(offers("member", landingFor("member"))).toBe(true);
    expect(offers("admin", landingFor("admin"))).toBe(true);
  });

  it("does not offer a member an administrator's page, even by its address", () => {
    for (const page of ["/flows", "/flows/0f3a", "/extensions", "/users", "/settings", "/tokens"]) {
      expect(offers("member", page), page).toBe(false);
      expect(offers("admin", page), page).toBe(true);
    }
    // A prefix is not a page: /voicemailbox is not /voicemail.
    expect(offers("member", "/voicemailbox")).toBe(false);
    expect(offers("member", "/voicemail")).toBe(true);
    // The call log is both of theirs: the API shows a member their own calls in it.
    expect(offers("member", "/calls")).toBe(true);
    expect(offers("admin", "/calls")).toBe(true);
    // So are the recordings: the API lists a member those of their own calls.
    expect(offers("member", "/recordings")).toBe(true);
    expect(offers("admin", "/recordings")).toBe(true);
    expect(offers("member", "/you")).toBe(true);
    expect(offers("admin", "/you")).toBe(true);
  });

  it("shows an operator acting as the organisation what an administrator sees, and a member what is theirs", () => {
    const organisation = { name: "Example Office", time_zone: "Europe/Amsterdam" };
    const languages = { locale: null, default_locale: null };
    const user = { user_id: "0f3a", name: "Sam Carter", email: "sam@example.com", extensions: ["201"] };
    const viewing: Me = { ...languages, organisation, view: { operator: "Robin Hale", expires_at: "2026-09-29T12:00:00Z" } };
    expect(roleOf(viewing)).toBe("admin");
    expect(roleOf({ ...languages, organisation, user: { ...user, role: "member" } })).toBe("member");
    expect(roleOf({ ...languages, organisation, user: { ...user, role: "admin" } })).toBe("admin");
  });

  it("reads a member from the session the server really sends", () => {
    // Written by the API's own test from what it answered (crates/siphon-pbx-api/tests/api.rs), so a field
    // renamed on one side fails here rather than showing a member an administrator's app.
    const me = memberSession as Me;
    expect(roleOf(me)).toBe("member");
    expect(me.user?.extensions).toEqual(["201"]);
    expect(Object.keys(me.user ?? {}).sort()).toEqual(["email", "extensions", "name", "role", "user_id"]);
    expect(offers(roleOf(me), landingFor(roleOf(me)))).toBe(true);
    expect(loadsDirectory(roleOf(me))).toBe(false);
  });

  it("loads the directory only for an administrator", () => {
    expect(loadsDirectory("admin")).toBe(true);
    expect(loadsDirectory("member")).toBe(false);
  });
});
