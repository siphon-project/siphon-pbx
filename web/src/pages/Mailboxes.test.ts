// Who shares a mailbox is set on the mailbox's own form, and only a mailbox a team shares takes members: a
// mailbox of an extension's own is read by whoever holds the extension, and the API refuses members on it.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Extension, Mailbox, OrganisationMail, OrganisationUser } from "../api/types";
import { EmailNotices, MailboxForm, emailRecipients, sameMembers } from "./Mailboxes";

afterEach(() => {
  vi.unstubAllGlobals();
});

const shared: Mailbox = { id: "sales", name: "Sales", greeting: null, max_message_secs: null, extension: null, members: ["u1"], email_delivery: "off" };
const personal: Mailbox = { ...shared, id: "vm-201", name: "Sam Carter (201)", extension: "201", members: [] };

function form(mailbox: Mailbox): string {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => new Response(JSON.stringify({ users: [], invites: [] }), { status: 200 })),
  );
  return renderToStaticMarkup(createElement(MailboxForm, { mailbox, onClose: () => undefined }));
}

describe("a mailbox's members", () => {
  it("are offered on a shared mailbox and not on one of an extension's own", () => {
    expect(form(shared)).toContain("Shared with");
    expect(form(personal)).not.toContain("Shared with");
    // A new mailbox is a shared one.
    vi.stubGlobal("fetch", vi.fn(async () => new Response("{}", { status: 200 })));
    expect(renderToStaticMarkup(createElement(MailboxForm, { onClose: () => undefined }))).toContain("Shared with");
  });

  it("are saved only when they changed, whatever their order", () => {
    expect(sameMembers(["a", "b"], ["b", "a"])).toBe(true);
    expect(sameMembers([], [])).toBe(true);
    expect(sameMembers(["a"], ["a", "a"])).toBe(true);
    expect(sameMembers(["a"], [])).toBe(false);
    expect(sameMembers(["a", "b"], ["a", "c"])).toBe(false);
  });
});

const sam: OrganisationUser = {
  id: "u1",
  name: "Sam Carter",
  email: "sam@example.com",
  role: "member",
  extensions: ["201"],
  created_at: "2026-09-29T09:00:00Z",
  identity_provider: false,
  admin_from_identity_provider: false,
  identity_provider_groups: [],
  spoken_language: null,
  second_factor: false,
  passkeys: 0,
};
const kim: OrganisationUser = { ...sam, id: "u2", name: "Kim Lee", email: "kim@example.com", extensions: [] };
const extensions: Extension[] = [
  { number: "201", name: "Sam Carter", mailbox: "vm-201", holder: "u1", outbound_caller_id: null, outbound_flow_id: null, registration_allowed: true, do_not_disturb: false, withhold_caller_id: false, reject_anonymous: false, forwarding: { always: null, busy: null, no_answer: null, no_answer_seconds: 20 } },
  { number: "202", name: "Front desk", mailbox: "vm-202", holder: null, outbound_caller_id: null, outbound_flow_id: null, registration_allowed: true, do_not_disturb: false, withhold_caller_id: false, reject_anonymous: false, forwarding: { always: null, busy: null, no_answer: null, no_answer_seconds: 20 } },
];
const serverSet: OrganisationMail = { own: null, instance_default: null, leaves_through: "instance" };
const noServer: OrganisationMail = { own: null, instance_default: null, leaves_through: null };

describe("emailing a mailbox's new messages", () => {
  it("goes to whoever holds the extension of a mailbox of its own, and to the members of a shared one", () => {
    expect(emailRecipients("201", [], extensions, [sam, kim])).toEqual([sam]);
    expect(emailRecipients("202", [], extensions, [sam, kim])).toEqual([]);
    // A member list is ignored on a personal mailbox, as the server ignores it.
    expect(emailRecipients("202", ["u2"], extensions, [sam, kim])).toEqual([]);
    expect(emailRecipients(null, ["u2"], extensions, [sam, kim])).toEqual([kim]);
    expect(emailRecipients(null, [], extensions, [sam, kim])).toEqual([]);
    expect(emailRecipients(null, ["u2"], extensions, null)).toBeNull();
  });

  it("names who it goes to, and warns when there is nobody or no mail server", () => {
    const render = (extension: string | null, recipients: OrganisationUser[] | null, mail: OrganisationMail | null) =>
      renderToStaticMarkup(createElement(EmailNotices, { extension, recipients, mail }));
    const named = render("201", [sam], serverSet);
    expect(named).toContain("Sam Carter (sam@example.com)");
    expect(named).not.toContain("No mail server");
    expect(render("202", [], serverSet)).toContain("Nobody holds extension 202");
    expect(render(null, [], serverSet)).toContain("shared with nobody yet");
    // The same recipients, with no server behind them: the warning is the server, not the people.
    const unsent = render("201", [sam], noServer);
    expect(unsent).toContain("Sam Carter (sam@example.com)");
    expect(unsent).toContain("No mail server is set up");
  });

  it("is off unless set, and attaching says the recording leaves the PBX", () => {
    const off = form(personal);
    expect(off).toContain("Email new messages");
    expect(off).toContain("Attach the recording");
    expect(off).toContain("Nobody is emailed");
    const attaching = form({ ...personal, email_delivery: "attach" });
    expect(attaching).toContain("leaves this PBX by email");
    expect(form({ ...personal, email_delivery: "notify" })).toContain("No audio leaves the PBX");
  });
});
