// The organisation's Arnacon page and the Arnacon line on an extension.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import fixture from "../api/arnacon.fixture.json";
import type { ArnaconConnection, Extension } from "../api/types";
import { ArnaconBinding } from "./Extensions";
import { ArnaconView } from "./Arnacon";

const connection = fixture.organisation as ArnaconConnection;
const extension = (number: string, name: string): Extension => ({
  number,
  name,
  mailbox: null,
  holder: null,
  outbound_caller_id: null,
  outbound_flow_id: null,
  registration_allowed: true,
  do_not_disturb: false,
  withhold_caller_id: false,
  reject_anonymous: false,
  forwarding: { always: null, busy: null, no_answer: null, no_answer_seconds: 20 },
});
const extensions: Extension[] = [extension("201", "Sam Carter"), extension("202", "Front desk"), extension("203", "Reception")];

function page(shown: ArnaconConnection): string {
  return renderToStaticMarkup(
    createElement(ArnaconView, {
      connection: shown,
      extensions,
      onBind: async () => undefined,
      onUnbind: () => undefined,
    }),
  );
}

describe("the Arnacon page", () => {
  it("lists each bound line with its extension's name, and offers every extension to bind", () => {
    const html = page(connection);
    expect(html).toContain("alice.example.global");
    expect(html).toContain("Sam Carter");
    expect(html).toContain("carol.example.global");
    expect(html).toContain('<option value="203">');
    // An extension that already has an identity says binding it again replaces that identity.
    expect(html).toContain("201 Sam Carter (replaces its app identity)");
    expect(html).toContain("<form");
  });

  it("says ringing an extension rings its app, and plainly that calls from the app are not routed yet", () => {
    const html = page(connection);
    expect(html).toContain("Ringing a bound extension rings its app beside its phones");
    expect(html).toContain("Calls from the app are not routed yet");
  });

  it("says a PBX with no app domain is not set up for Arnacon, with no form to fill in", () => {
    const html = page({ enabled: false, domain: null, lines: [] });
    expect(html).toContain("not set up for Arnacon");
    expect(html).not.toContain("<form");
    // The positive control: enabled, the form is there.
    expect(page(connection)).toContain("<form");
  });
});

describe("an extension bound to Arnacon", () => {
  it("shows the app identity, that it rings beside the phones, and that calls from it are not routed yet", () => {
    const html = renderToStaticMarkup(createElement(ArnaconBinding, { identity: "alice.example.global" }));
    expect(html).toContain("alice.example.global");
    expect(html).toContain("rings beside the extension");
    expect(html).toContain("not routed yet");
  });
});
