import { describe, expect, it } from "vitest";
import type { Me, Section } from "./api/types";
import { EVERYTHING, NO_SECTIONS, SECTION_INFO, accessOf, holds, missing, sectionDescription, sectionLabel, sectionRefusalMessage } from "./sections";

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

describe("what a user holds", () => {
  it("is every section for an administrator, and an operator acting as the organisation reads as one", () => {
    const viewing: Me = { ...languages, organisation, view: { operator: "Robin Hale", expires_at: "2026-09-29T12:00:00Z" } };
    for (const me of [as("admin", []), viewing]) {
      const access = accessOf(me);
      expect(access.administrator).toBe(true);
      expect(holds(access, "data_sharing")).toBe(true);
    }
  });

  it("is, for a member, exactly the sections their groups grant, beside a member with none", () => {
    const access = accessOf(as("member", ["flows", "prompts"]));
    expect(holds(access, "flows")).toBe(true);
    expect(holds(access, "prompts")).toBe(true);
    expect(holds(access, "queues")).toBe(false);
    expect(holds(accessOf(as("member", [])), "flows")).toBe(false);
    expect(holds(NO_SECTIONS, "flows")).toBe(false);
    expect(holds(EVERYTHING, "flows")).toBe(true);
  });

  it("carries the organisation's time zone for a user who may not read the settings", () => {
    expect(accessOf(as("member", [])).zone).toBe("Europe/Amsterdam");
  });
});

describe("the words for a section", () => {
  it("says plainly that data sharing decides where caller audio and data go", () => {
    expect(sectionDescription("data_sharing")).toMatch(/where caller audio and data go/);
  });

  it("has a label and a line for every section the server offers", () => {
    for (const [name, info] of Object.entries(SECTION_INFO)) {
      expect(info.label, name).not.toBe("");
      expect(info.description, name).not.toBe("");
    }
    expect(Object.keys(SECTION_INFO)).toHaveLength(13);
  });

  it("shows a section it does not know by the name the server gave it", () => {
    expect(sectionLabel("call_parking")).toBe("call_parking");
    expect(sectionDescription("call_parking")).toBeNull();
    expect(sectionLabel("feature_codes")).toBe("Feature codes");
  });

  it("tells a member which section to ask for", () => {
    expect(missing("trunks")).toBe("Ask an administrator for trunks.");
  });
});

describe("a refusal that names a section", () => {
  // The message the server sends (crates/siphon-pbx-api/src/session.rs).
  const sent = "this needs an administrator of the organisation, or a permission group that grants feature_codes";

  it("says which section to ask an administrator for", () => {
    expect(sectionRefusalMessage("section_required", sent)).toBe("Ask an administrator for feature_codes.");
  });

  it("falls back to a plain ask when the message names none", () => {
    expect(sectionRefusalMessage("section_required", "forbidden")).toBe("Ask an administrator for this permission.");
  });

  it("leaves every other refusal as the server worded it, admin_only included", () => {
    expect(sectionRefusalMessage("admin_only", "this needs an administrator of the organisation")).toBeNull();
    expect(sectionRefusalMessage("http", sent)).toBeNull();
  });
});

describe("the call log and the recordings", () => {
  it("are two sections, each with its own words, and holding one does not hold the other", () => {
    expect(sectionLabel("calls")).toBe("Calls");
    expect(sectionLabel("recordings")).toBe("Recordings");
    expect(sectionDescription("recordings")).toContain("play");
    const access = accessOf(as("member", ["calls"]));
    expect(holds(access, "calls")).toBe(true);
    expect(holds(access, "recordings")).toBe(false);
    expect(holds(accessOf(as("member", ["recordings"])), "recordings")).toBe(true);
  });
});
