// An organisation without a dialling plan is flagged wherever its plan is shown or edited: the operator's card
// on the organisation, and the organisation's own settings panel.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { NumberPlan, OrganisationRecord } from "../api/types";
import { DiallingPlanPanel } from "../components/DiallingPlan";
import { DiallingPlanCard } from "./DiallingPlanCard";

const WARNING = "No dialling plan yet";

const plan: NumberPlan = {
  country_code: "99",
  national_prefix: "0",
  international_prefix: "00",
  emergency_numbers: ["112"],
  premium_prefixes: [],
  extension_digits: 6,
};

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
  teams_label: null,
  dialling_plan: null,
  has_administrator: true,
  open_invite: null,
  disabled_at: null,
};

function card(shown: OrganisationRecord): string {
  return renderToStaticMarkup(
    createElement(DiallingPlanCard, { id: shown.id, record: shown, onRecord: () => undefined }),
  );
}

function panel(stored: NumberPlan | null, loaded: boolean): string {
  return renderToStaticMarkup(
    createElement(DiallingPlanPanel, { stored, loaded, countries: [], onSave: async () => undefined }),
  );
}

describe("an organisation without a dialling plan", () => {
  it("is warned of on the operator's card, which offers to set one", () => {
    const html = card(record);
    expect(html).toContain(WARNING);
    expect(html).toContain('role="status"');
    expect(html).toContain("Dialling");
  });

  it("is not warned of once it has one, and the card shows the plan it has", () => {
    const html = card({ ...record, dialling_plan: plan });
    expect(html).not.toContain(WARNING);
    expect(html).toContain('value="99"');
    expect(html).toContain("Saved");
  });

  it("is warned of on its own settings panel once the plan is read, and not before", () => {
    expect(panel(null, true)).toContain(WARNING);
    // Not yet read: nothing is known, so nothing is claimed.
    expect(panel(null, false)).not.toContain(WARNING);
    // The control: read, with a plan.
    expect(panel(plan, true)).not.toContain(WARNING);
  });
});

describe("the longest extension number", () => {
  it("is a field of the plan, showing what is stored", () => {
    const html = panel({ ...plan, extension_digits: 3 }, true);
    expect(html).toContain("Longest extension number");
    expect(html).toContain('value="3"');
    // The control: another stored length shows as that one.
    expect(panel({ ...plan, extension_digits: 5 }, true)).toContain('value="5"');
  });
});
