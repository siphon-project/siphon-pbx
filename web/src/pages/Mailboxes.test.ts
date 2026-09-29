// Who shares a mailbox is set on the mailbox's own form, and only a mailbox a team shares takes members: a
// mailbox of an extension's own is read by whoever holds the extension, and the API refuses members on it.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Mailbox } from "../api/types";
import { MailboxForm, sameMembers } from "./Mailboxes";

afterEach(() => {
  vi.unstubAllGlobals();
});

const shared: Mailbox = { id: "sales", name: "Sales", greeting: null, max_message_secs: null, extension: null, members: ["u1"] };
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
