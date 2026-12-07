import { describe, expect, it } from "vitest";
import memberSession from "./api/member-session.fixture.json";
import type { Me, Section } from "./api/types";
import { directorySource, landingFor, listedParts, navFor, offers, roleOf, showsCount } from "./nav";
import { type Access, EVERYTHING, NO_SECTIONS, accessOf } from "./sections";

const entries = (access: Access) => navFor(access).flatMap((section) => section.entries);
const paths = (access: Access) => entries(access).map((entry) => entry.to);
const member = (...sections: Section[]): Access => ({ ...NO_SECTIONS, sections });

const organisation = { name: "Example Office", time_zone: "Europe/Amsterdam" };
const languages = { locale: null, default_locale: null, spoken_language: null };
const user = {
  user_id: "0f3a",
  name: "Sam Carter",
  email: "sam@example.com",
  extensions: ["201"],
  second_factor: { required: false, standing: "not_required" as const, deadline: null },
};
const as = (role: "admin" | "member", sections: Section[]): Me => ({ ...languages, organisation, user: { ...user, role, sections } });

describe("what the app offers", () => {
  it("offers a member with no group their voicemail, calls, recordings and account, and nothing else", () => {
    expect(paths(NO_SECTIONS)).toEqual(["/calls", "/recordings", "/voicemail", "/you"]);
    // Nothing they are offered counts from the directory, which they have no section to read.
    expect(entries(NO_SECTIONS).some((entry) => showsCount(NO_SECTIONS, entry))).toBe(false);
  });

  it("offers an administrator every page, the people among them, and each once", () => {
    const admin = paths(EVERYTHING);
    for (const page of ["/calls", "/recordings", "/flows", "/extensions", "/voicemail", "/users", "/trunks", "/tokens", "/settings"]) {
      expect(admin).toContain(page);
    }
    expect(new Set(admin).size).toBe(admin.length);
    // Their own account is the account panel's, not a page of the sidebar.
    expect(admin).not.toContain("/you");
  });

  it("adds to a member the pages of the sections they hold, and only those", () => {
    const sections: [Section, string[]][] = [
      ["flows", ["/flows"]],
      ["schedules", ["/schedules", "/overrides"]],
      ["prompts", ["/prompts"]],
      ["queues", ["/queues"]],
      ["extensions", ["/extensions"]],
      ["feature_codes", ["/feature-codes"]],
      ["trunks", ["/trunks"]],
      ["settings", ["/settings"]],
      ["integrations", ["/teams", "/whatsapp", "/arnacon"]],
      ["data_sharing", ["/ai-providers", "/voice-bots", "/announcement-endpoints", "/transcription", "/translator", "/recording-delivery", "/cdr-delivery"]],
      // These two widen pages a member already has: no page of their own.
      ["mailboxes", []],
      ["recordings", []],
      // Call records are the calls section's own page: the call log is a member's, the records are billing's.
      ["calls", ["/call-records"]],
    ];
    const always = paths(NO_SECTIONS);
    for (const [section, pages] of sections) {
      expect(paths(member(section)), section).toEqual(expect.arrayContaining([...always, ...pages]));
      expect(paths(member(section)).length, section).toBe(always.length + pages.length);
      // The positive control beside the refusals: the same pages are not offered without the section.
      for (const page of pages) expect(offers(NO_SECTIONS, page), page).toBe(false);
      for (const page of pages) expect(offers(member(section), page), page).toBe(true);
    }
  });

  it("never offers a member what no group can grant, whatever they hold", () => {
    const everything = member("flows", "schedules", "prompts", "queues", "extensions", "mailboxes", "calls", "recordings", "feature_codes", "trunks", "settings", "integrations", "data_sharing");
    for (const page of ["/users", "/tokens"]) {
      expect(offers(everything, page), page).toBe(false);
      expect(offers(EVERYTHING, page), page).toBe(true);
    }
  });

  it("opens on the flows for whoever may build them, and a member on their voicemail", () => {
    expect(landingFor(EVERYTHING)).toBe("/flows");
    expect(landingFor(member("flows"))).toBe("/flows");
    expect(landingFor(NO_SECTIONS)).toBe("/voicemail");
    expect(landingFor(member("trunks"))).toBe("/voicemail");
    for (const access of [EVERYTHING, member("flows"), NO_SECTIONS, member("trunks")]) {
      expect(offers(access, landingFor(access))).toBe(true);
    }
  });

  it("offers the flow editor with the flows and not without", () => {
    expect(offers(member("flows"), "/flows/0f3a")).toBe(true);
    expect(offers(NO_SECTIONS, "/flows/0f3a")).toBe(false);
    expect(offers(member("prompts"), "/flows/0f3a")).toBe(false);
    // A prefix is not a page: /voicemailbox is not /voicemail.
    expect(offers(NO_SECTIONS, "/voicemailbox")).toBe(false);
    expect(offers(NO_SECTIONS, "/voicemail")).toBe(true);
    expect(offers(NO_SECTIONS, "/you")).toBe(true);
    expect(offers(EVERYTHING, "/you")).toBe(true);
  });

  it("shows an operator acting as the organisation what an administrator sees, and a member what is theirs", () => {
    const viewing: Me = { ...languages, organisation, view: { operator: "Robin Hale", expires_at: "2026-09-29T12:00:00Z" } };
    expect(roleOf(viewing)).toBe("admin");
    expect(accessOf(viewing).administrator).toBe(true);
    expect(accessOf(as("member", [])).administrator).toBe(false);
    expect(accessOf(as("admin", [])).administrator).toBe(true);
    expect(accessOf(as("member", ["trunks"])).sections).toEqual(["trunks"]);
  });

  it("reads a member from the session the server really sends", () => {
    // Written by the API's own test from what it answered (crates/siphon-pbx-api/tests/api.rs), so a field
    // renamed on one side fails here rather than showing a member an administrator's app.
    const me = memberSession as Me;
    expect(roleOf(me)).toBe("member");
    expect(me.user?.extensions).toEqual(["201"]);
    expect(Object.keys(me.user ?? {}).sort()).toEqual(["email", "extensions", "name", "role", "second_factor", "sections", "user_id"]);
    expect(me.user?.sections).toEqual([]);
    const access = accessOf(me);
    expect(offers(access, landingFor(access))).toBe(true);
    expect(directorySource(me)).toBe("none");
    expect(paths(access)).toEqual(["/calls", "/recordings", "/voicemail", "/you"]);
  });
});

describe("the call detail record pages", () => {
  it("are offered next to the calls to an administrator, and under System beside recording delivery", () => {
    const admin = paths(EVERYTHING);
    expect(admin.indexOf("/call-records")).toBe(admin.indexOf("/calls") + 1);
    expect(admin.indexOf("/cdr-delivery")).toBe(admin.indexOf("/recording-delivery") + 1);
    expect(navFor(EVERYTHING).find((section) => section.label === "System")?.entries.map((entry) => entry.to)).toContain("/cdr-delivery");
  });

  it("are offered to a member only with the section that owns each", () => {
    expect(offers(NO_SECTIONS, "/call-records")).toBe(false);
    expect(offers(member("recordings", "mailboxes"), "/call-records")).toBe(false);
    expect(offers(member("calls"), "/call-records")).toBe(true);
    expect(offers(NO_SECTIONS, "/cdr-delivery")).toBe(false);
    expect(offers(member("calls"), "/cdr-delivery")).toBe(false);
    expect(offers(member("data_sharing"), "/cdr-delivery")).toBe(true);
    // A prefix is not a page.
    expect(offers(member("calls"), "/call-recordsx")).toBe(false);
  });

  it("show no count and widen nothing", () => {
    for (const entry of entries(EVERYTHING).filter((one) => one.to === "/call-records" || one.to === "/cdr-delivery")) {
      expect(entry.count).toBeUndefined();
      expect(entry.widenedBy).toBeUndefined();
    }
  });
});

describe("counts in the sidebar", () => {
  it("show for an administrator, and for a member only on what a section they hold owns", () => {
    const counted = (access: Access) => entries(access).filter((entry) => showsCount(access, entry)).map((entry) => entry.to);
    expect(counted(EVERYTHING)).toContain("/schedules");
    expect(counted(EVERYTHING)).toContain("/voicemail");
    expect(counted(member("flows"))).toEqual([]);
    expect(counted(member("flows", "schedules"))).toEqual(["/schedules", "/overrides"]);
    // The voicemail count is every mailbox: only with the section that widens it.
    expect(counted(member("mailboxes"))).toEqual(["/voicemail"]);
  });
});

describe("how the directory loads", () => {
  it("is the lists for an administrator, the read-only route for a flows holder, and the held lists otherwise", () => {
    expect(directorySource(as("admin", []))).toBe("lists");
    expect(directorySource(as("member", []))).toBe("none");
    expect(directorySource(as("member", ["flows"]))).toBe("choices");
    // Sections that own lists, without flows: those lists, not the designer's route.
    expect(directorySource(as("member", ["prompts", "queues"]))).toBe("lists");
    // A section with no list behind it reads nothing.
    expect(directorySource(as("member", ["settings", "calls"]))).toBe("none");
  });

  it("lists only the parts of the sections a member holds", () => {
    expect(listedParts(member("prompts", "queues"))).toEqual(["prompts", "queues"]);
    expect(listedParts(member("schedules"))).toEqual(["schedules", "toggles"]);
    expect(listedParts(member("flows"))).toEqual([]);
    // The trunks section owns the numbers beside the trunks.
    expect(listedParts(member("trunks"))).toEqual(["trunks", "numbers"]);
    expect(listedParts(EVERYTHING)).toHaveLength(14);
  });

  it("lists the endpoint the operator provides beside the bot it provides", () => {
    // Left out, the designer never loads it and a remote announcement block cannot name it.
    expect(listedParts(EVERYTHING)).toContain("providedAnnouncementEndpoint");
    expect(listedParts(member("data_sharing"))).toEqual([
      "voiceBots",
      "announcementEndpoints",
      "providedVoiceBot",
      "providedAnnouncementEndpoint",
    ]);
  });
});

describe("which section widens the calls and recordings pages", () => {
  const widened = (path: string) =>
    navFor(NO_SECTIONS)
      .flatMap((section) => section.entries)
      .find((entry) => entry.to === path)?.widenedBy;

  it("is calls for the call log and recordings for the recordings, each its own", () => {
    expect(widened("/calls")).toBe("calls");
    expect(widened("/recordings")).toBe("recordings");
  });

  it("opens no page for recordings, since a member already has it for their own calls", () => {
    expect(paths(member("recordings"))).toEqual(paths(NO_SECTIONS));
  });

  it("adds only the call records page for calls: the call log is the member's already", () => {
    expect(paths(member("calls"))).toEqual(["/calls", "/call-records", "/recordings", "/voicemail", "/you"]);
  });
});
