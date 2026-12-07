import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { GroupForm } from "./components/PermissionGroups";
import type { OrganisationUser, PermissionGroup, Section } from "./api/types";
import { groupProblem, groupsOf, sameSet, sectionChoices, sectionsSummary, withSection } from "./permissionGroups";

const OFFERED: Section[] = [
  "flows", "schedules", "prompts", "queues", "extensions", "mailboxes", "calls", "recordings", "feature_codes", "trunks", "settings", "integrations", "data_sharing",
];

const group = (id: string, name: string, sections: Section[], members: string[]): PermissionGroup => ({
  id,
  name,
  sections,
  members,
  created_at: "2026-11-18T09:00:00Z",
});

const person = (id: string, name: string, role: "admin" | "member"): OrganisationUser => ({
  id,
  name,
  email: `${id}@example.com`,
  role,
  extensions: [],
  identity_provider: false,
  admin_from_identity_provider: false,
  identity_provider_groups: [],
  spoken_language: null,
  second_factor: false,
  passkeys: 0,
  created_at: "2026-11-01T09:00:00Z",
});

describe("who is in which group", () => {
  const groups = [group("g1", "Reception", ["queues"], ["u1", "u2"]), group("g2", "Telephony", ["trunks"], ["u2"])];

  it("lists the groups a person is in, in the order the groups are listed", () => {
    expect(groupsOf(groups, "u2").map((entry) => entry.name)).toEqual(["Reception", "Telephony"]);
    expect(groupsOf(groups, "u1").map((entry) => entry.name)).toEqual(["Reception"]);
  });

  it("lists none for somebody in no group", () => {
    expect(groupsOf(groups, "u3")).toEqual([]);
  });
});

describe("the sections on offer", () => {
  it("are the server's list, each with its words, and an unknown one by its name", () => {
    const choices = sectionChoices([...OFFERED, "call_parking" as Section]);
    expect(choices.map((choice) => choice.name)).toEqual([...OFFERED, "call_parking"]);
    expect(choices.find((choice) => choice.name === "data_sharing")?.description).toMatch(/where caller audio and data go/);
    expect(choices.at(-1)).toEqual({ name: "call_parking", label: "call_parking", description: null });
  });

  it("are ticked and unticked in the server's order, keeping one the server no longer offers", () => {
    expect(withSection(["queues"], OFFERED, "flows", true)).toEqual(["flows", "queues"]);
    expect(withSection(["flows", "queues"], OFFERED, "flows", false)).toEqual(["queues"]);
    expect(withSection(["queues", "retired" as Section], OFFERED, "flows", true)).toEqual(["flows", "queues", "retired"]);
  });

  it("are summarised by label, or as nothing", () => {
    expect(sectionsSummary(["feature_codes", "trunks"])).toBe("Feature codes, Trunks");
    expect(sectionsSummary([])).toBe("nothing yet");
  });
});

describe("saving a group", () => {
  it("needs a name, and a blank one is told so", () => {
    expect(groupProblem("")).toBe("Give the group a name.");
    expect(groupProblem("   ")).toBe("Give the group a name.");
    expect(groupProblem("Reception")).toBeNull();
  });

  it("sets members only when they changed, whatever their order", () => {
    expect(sameSet(["a", "b"], ["b", "a"])).toBe(true);
    expect(sameSet(["a"], [])).toBe(false);
    expect(sameSet([], [])).toBe(true);
  });
});

describe("the group form", () => {
  const people = [person("u1", "Sam Carter", "member"), person("u2", "Robin Hale", "admin")];
  const form = (existing: PermissionGroup | null, offered: Section[] = OFFERED) =>
    renderToStaticMarkup(createElement(GroupForm, { group: existing, offered, users: people, onClose: () => undefined, onSaved: () => undefined }));

  it("shows every offered section with its line, and says what data sharing decides", () => {
    const markup = form(null);
    for (const name of ["Flows", "Schedules", "Prompts", "Queues", "Extensions", "Mailboxes", "Calls", "Feature codes", "Trunks", "Settings", "Integrations", "Data sharing"]) {
      expect(markup).toContain(name);
    }
    expect(markup).toContain("where caller audio and data go");
  });

  it("lists a member as editable and an administrator disabled with a hint that groups apply to members", () => {
    const markup = form(null);
    const boxes = markup.match(/<input type="checkbox"[^>]*>/g) ?? [];
    const memberBox = boxes.filter((box) => !box.includes("style="));
    // Sections carry a style attribute; the two people's boxes do not.
    expect(memberBox).toHaveLength(2);
    expect(memberBox.filter((box) => box.includes("disabled"))).toHaveLength(1);
    expect(markup).toContain("Sam Carter");
    expect(markup).toContain("Robin Hale");
    expect(markup).toContain("Groups take effect when the role is member");
    // The control: Sam's box is the enabled one, so the disabled one is Robin's by role, not by accident.
    expect(markup.indexOf("Sam Carter")).toBeLessThan(markup.indexOf("Robin Hale"));
    expect(memberBox[0]).not.toContain("disabled");
    expect(memberBox[1]).toContain("disabled");
  });

  it("opens an existing group with its sections and members ticked, and a new one with none", () => {
    const ticked = (markup: string) => (markup.match(/checked=""/g) ?? []).length;
    expect(ticked(form(null))).toBe(0);
    expect(ticked(form(group("g1", "Reception", ["queues", "trunks"], ["u1"])))).toBe(3);
  });

  it("renders a section the console does not know by its name", () => {
    expect(form(null, [...OFFERED, "call_parking" as Section])).toContain("call_parking");
  });
});
