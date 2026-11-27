// The organisation's Teams page and the Teams line on an extension.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import fixture from "../api/teams.fixture.json";
import type { Extension, TeamsConnection } from "../api/types";
import { TeamsBinding } from "./Extensions";
import { TeamsView } from "./Teams";

const connection = fixture.organisation as TeamsConnection;
const extensions: Extension[] = [
  { number: "201", name: "Sam Carter", mailbox: null, holder: null, outbound_caller_id: null, outbound_flow_id: null, registration_allowed: true, do_not_disturb: false, withhold_caller_id: false, reject_anonymous: false, forwarding: { always: null, busy: null, no_answer: null, no_answer_seconds: 20 } },
  { number: "202", name: "Front desk", mailbox: null, holder: null, outbound_caller_id: null, outbound_flow_id: null, registration_allowed: true, do_not_disturb: false, withhold_caller_id: false, reject_anonymous: false, forwarding: { always: null, busy: null, no_answer: null, no_answer_seconds: 20 } },
  { number: "203", name: "Reception", mailbox: null, holder: null, outbound_caller_id: null, outbound_flow_id: null, registration_allowed: true, do_not_disturb: false, withhold_caller_id: false, reject_anonymous: false, forwarding: { always: null, busy: null, no_answer: null, no_answer_seconds: 20 } },
];

function page(shown: TeamsConnection): string {
  return renderToStaticMarkup(
    createElement(TeamsView, {
      connection: shown,
      extensions,
      onBind: async () => undefined,
      onUnbind: () => undefined,
    }),
  );
}

describe("the Teams page", () => {
  it("lists each bound line with its extension's name, and offers every extension to bind", () => {
    const html = page(connection);
    expect(html).toContain("+15550101");
    expect(html).toContain("Sam Carter");
    expect(html).toContain("+15550102");
    expect(html).toContain('<option value="203">');
    // An extension that already rings a Teams user says that binding it again replaces that user.
    expect(html).toContain("201 Sam Carter (replaces its Teams user)");
    expect(html).toContain("rings that user in Teams, and only there");
  });

  it("gives the Microsoft 365 steps with the organisation's own derived trunk filled in, as Microsoft's", () => {
    const html = page(connection);
    expect(html).toContain("These steps are Microsoft&#x27;s");
    expect(html).toContain("Add the domain office.sbc.example.com");
    expect(html).toContain("Set-CsOnlineVoiceRoute -Identity &lt;route&gt; -OnlinePstnGatewayList @{add=&quot;office.sbc.example.com&quot;}");
    expect(html).toContain("-PhoneNumberType DirectRouting");
  });

  it("sends an organisation that is not connected to its operator, with no form to fill in", () => {
    const html = page({ ...connection, label: null, fqdn: null, lines: [] });
    expect(html).toContain("Ask your operator to connect Teams");
    expect(html).not.toContain("<form");
    expect(html).not.toContain("Set-CsOnlineVoiceRoute");
    // The positive control: connected, the form is there.
    expect(page(connection)).toContain("<form");
  });

  it("says a PBX that is no Teams SBC is not set up for it", () => {
    const html = page({ enabled: false, sbc_fqdn: null, port: 5068, label: null, fqdn: null, lines: [] });
    expect(html).toContain("not set up for Microsoft Teams");
    expect(html).not.toContain("<form");
  });
});

describe("an extension bound to Teams", () => {
  it("shows the Teams user's number and that it rings in Teams only", () => {
    const html = renderToStaticMarkup(createElement(TeamsBinding, { number: "+15550101" }));
    expect(html).toContain("+15550101");
    expect(html).toContain("in Teams only");
  });
});
