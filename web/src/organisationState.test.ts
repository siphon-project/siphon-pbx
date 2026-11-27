import { describe, expect, it } from "vitest";
import type { OrganisationRecord } from "./api/types";
import { progress, serviceActions } from "./organisationState";

const record = (change: Partial<OrganisationRecord> = {}): OrganisationRecord => ({
  id: "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b",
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
  ...change,
});

describe("an organisation's state in the console", () => {
  it("says disabled before anything else, and what it waits for otherwise", () => {
    expect(progress(record())).toEqual({ className: "pill ok", label: "Set up" });
    expect(progress(record({ disabled_at: "2026-10-20T09:00:00Z" }))).toEqual({ className: "pill crit", label: "Disabled" });
    // Disabled wins even over a missing hostname, which would otherwise be the warning shown.
    expect(progress(record({ hostnames: [], disabled_at: "2026-10-20T09:00:00Z" })).label).toBe("Disabled");
    expect(progress(record({ hostnames: [] })).label).toBe("No hostname");
  });

  it("offers deleting only once it is disabled, and disabling only while it is enabled", () => {
    expect(serviceActions(record())).toEqual({ disable: true, enable: false, delete: false });
    expect(serviceActions(record({ disabled_at: "2026-10-20T09:00:00Z" }))).toEqual({
      disable: false,
      enable: true,
      delete: true,
    });
  });
});
