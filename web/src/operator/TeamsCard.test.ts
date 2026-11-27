// The operator's Teams card: the subdomain, and everything the operator sets up outside siphon-pbx for it.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import fixture from "../api/teams.fixture.json";
import type { OrganisationRecord, TeamsDeployment } from "../api/types";
import { TeamsConnectionCard } from "./TeamsCard";

const deployment = fixture.operator as TeamsDeployment;
const record: OrganisationRecord = {
  id: "00000000-0000-4000-8000-000000000001",
  name: "Example Office",
  time_zone: "Europe/Amsterdam",
  hostnames: ["office.example.com"],
  sip_domain: null,
  ims_domain: null,
  ims_pcscf: null,
  conference_factory_uri: null,
  external_ref: null,
  teams_label: "office",
  dialling_plan: null,
  has_administrator: true,
  open_invite: null,
  disabled_at: null,
};

function card(shown: OrganisationRecord, on: TeamsDeployment): string {
  return renderToStaticMarkup(
    createElement(TeamsConnectionCard, { id: shown.id, record: shown, deployment: on, onRecord: () => undefined }),
  );
}

describe("the operator's Teams card", () => {
  it("shows a connected organisation's derived trunk, its DNS record, both certificate names and the carrier trunk", () => {
    const html = card(record, deployment);
    expect(html).toContain("office.sbc.example.com");
    expect(html).toContain("A or AAAA record");
    expect(html).toContain("CNAME");
    expect(html).toContain("*.sbc.example.com");
    expect(html).toContain("a wildcard does not cover the base itself");
    expect(html).toContain("New-CSOnlinePSTNGateway -FQDN sbc.example.com -SIPSignalingPort 5068 -ForwardPAI $true");
    expect(html).toContain("Run once, in your own Microsoft 365 tenant as the carrier");
  });

  it("names no derived trunk or DNS record before the organisation has a subdomain, and still says what the deployment needs", () => {
    const html = card({ ...record, teams_label: null }, deployment);
    expect(html).not.toContain("office.sbc.example.com");
    expect(html).not.toContain("A or AAAA record");
    expect(html).toContain("New-CSOnlinePSTNGateway");
  });

  it("offers no subdomain on a deployment that is no Teams SBC, only taking away one it kept", () => {
    const off: TeamsDeployment = { enabled: false, sbc_fqdn: null, port: 5068 };
    const kept = card(record, off);
    expect(kept).toContain("not a Teams Direct Routing SBC");
    expect(kept).not.toContain('aria-label="Teams subdomain"');
    expect(kept).toContain("Remove subdomain");
    const none = card({ ...record, teams_label: null }, off);
    expect(none).not.toContain("Remove subdomain");
    // The positive control: on the SBC the field is there.
    expect(card(record, deployment)).toContain('aria-label="Teams subdomain"');
  });
});
