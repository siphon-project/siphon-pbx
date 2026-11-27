// The extension's call-handling form: the caller ID default sits beside do-not-disturb and the forwards.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { Extension } from "../api/types";
import { CallsIn } from "./CallsIn";

const extension: Extension = {
  number: "201",
  name: "Sam Carter",
  mailbox: null,
  holder: null,
  outbound_caller_id: null,
  outbound_flow_id: null,
  registration_allowed: true,
  do_not_disturb: false,
  withhold_caller_id: false, reject_anonymous: false,
  forwarding: { always: null, busy: null, no_answer: null, no_answer_seconds: 20 },
};

function form(shown: Extension): string {
  return renderToStaticMarkup(
    createElement(CallsIn, {
      extension: shown,
      onDoNotDisturb: () => undefined,
      onWithholdCallerId: () => undefined,
      onRejectAnonymous: () => undefined,
      onForwarding: () => undefined,
    }),
  );
}

describe("the call-handling form", () => {
  it("offers to withhold the number, and says emergency calls always show it", () => {
    const html = form(extension);
    expect(html).toContain("Withhold my number");
    expect(html).toContain("Emergency calls always show it");
  });

  it("shows the switch as set for an extension that withholds, and not for one that does not", () => {
    const withholding = form({ ...extension, withhold_caller_id: true });
    const presenting = form(extension);
    expect(withholding).not.toEqual(presenting);
    expect(withholding).toContain('aria-checked="true"');
    expect(presenting).not.toContain('aria-checked="true"');
  });

  it("offers to reject anonymous callers, and shows the switch as set only for an extension that does", () => {
    const rejecting = form({ ...extension, reject_anonymous: true });
    const accepting = form(extension);
    expect(accepting).toContain("Reject anonymous callers");
    expect(rejecting).toContain("Reject anonymous callers");
    expect(rejecting).not.toEqual(accepting);
    expect(rejecting).toContain('aria-checked="true"');
    // The control: nothing else on the form is on for this extension, so the switch above is the rejection.
    expect(accepting).not.toContain('aria-checked="true"');
  });
});
