import { describe, expect, it } from "vitest";

import fixture from "./api/retention.fixture.json";
import type { OperatorOrganisationRetention, OrganisationRetention, RetentionPolicyView } from "./api/types";
import {
  bytesOfGigabytes,
  daysProblem,
  describeEffective,
  draftProblem,
  draftsOf,
  gigabytesOf,
  policyOf,
} from "./retention";

// Written by the API's own test from what it answered (crates/siphon-pbx-api/tests/api.rs), so a field renamed
// on one side fails here rather than leaving the Retention cards reading nothing.
const organisation = fixture.organisation as OrganisationRetention;
const held = fixture.held_organisation as OrganisationRetention;
const policy = fixture.operator as RetentionPolicyView;
const organisations = fixture.operator_organisations as OperatorOrganisationRetention[];

describe("what the organisation is told", () => {
  it("says a value cut into the operator's range is clamped, and a plain one is not", () => {
    const recordings = organisation.kinds.find((kind) => kind.kind === "recordings");
    const outboxes = organisation.kinds.find((kind) => kind.kind === "delivery_outboxes");
    expect(recordings?.choice).toEqual({ days: 35, set_by: "organisation" });
    expect(describeEffective(recordings!.effective)).toMatch(/after 20 days.*outside the operator's range/);
    expect(describeEffective(outboxes!.effective)).toBe("Deleted after 7 days");
  });

  it("says a held organisation keeps everything, and lists only the kinds the operator bounded", () => {
    expect(describeEffective(held.kinds[0]!.effective)).toMatch(/legal hold/);
    expect(held.held).toBe(true);
    expect(organisation.kinds.map((kind) => kind.kind)).toEqual(["recordings", "delivery_outboxes"]);
    expect(organisation.kinds.every((kind) => kind.kind !== "sip_traces")).toBe(true);
    expect(organisations[0]!.name).toBe("Example Office");
  });
});

describe("daysProblem", () => {
  it("accepts a value inside the range and names the range when outside it", () => {
    expect(daysProblem(7, 7, 20)).toBeNull();
    expect(daysProblem(20, 7, 20)).toBeNull();
    expect(daysProblem(6, 7, 20)).toMatch(/between 7 and 20/);
    expect(daysProblem(21, 7, 20)).toMatch(/between 7 and 20/);
    expect(daysProblem(null, 7, 20)).toMatch(/number of days/);
  });
});

describe("the operator's policy form", () => {
  it("reads a stored policy as drafts, only for the kinds a sweep enforces", () => {
    const drafts = draftsOf(policy);
    expect(Object.keys(drafts).sort()).toEqual([
      "audit_log",
      "call_history",
      "delivery_outboxes",
      "recordings",
      "sip_traces",
      "transcripts",
    ]);
    // The control: the voicemail kinds have no sweep yet, so the form has no row for them.
    expect(Object.keys(drafts).some((kind) => kind.startsWith("voicemail"))).toBe(false);
    expect(drafts.recordings).toEqual({
      enabled: true,
      default_days: 20,
      min_days: 7,
      max_days: 20,
      organisations_may_change: true,
    });
  });

  it("round-trips the stored policy through the form unchanged", () => {
    const written = policyOf(draftsOf(policy), policy.limits);
    expect(written.rules).toEqual({
      recordings: policy.kinds.find((kind) => kind.kind === "recordings")?.rule,
      sip_traces: policy.kinds.find((kind) => kind.kind === "sip_traces")?.rule,
      delivery_outboxes: policy.kinds.find((kind) => kind.kind === "delivery_outboxes")?.rule,
    });
    expect(written.limits).toEqual(policy.limits);
  });

  it("drops a switched-off kind from the policy, which is what removes its rule", () => {
    const drafts = draftsOf(policy);
    drafts.recordings = { ...drafts.recordings!, enabled: false };
    expect(Object.keys(policyOf(drafts, policy.limits).rules).sort()).toEqual(["delivery_outboxes", "sip_traces"]);
  });

  it("never lets organisations change SIP traces, whatever the draft says", () => {
    const drafts = draftsOf(policy);
    drafts.sip_traces = { ...drafts.sip_traces!, organisations_may_change: true };
    expect(policyOf(drafts, policy.limits).rules.sip_traces?.organisations_may_change).toBe(false);
  });

  it("refuses a default outside the range beside one inside it", () => {
    const drafts = draftsOf(policy);
    expect(draftProblem("recordings", drafts.recordings!)).toBeNull();
    expect(draftProblem("recordings", { ...drafts.recordings!, default_days: 50 })).toMatch(/between the minimum/);
    expect(draftProblem("recordings", { ...drafts.recordings!, min_days: null })).toMatch(/all three/);
    expect(draftProblem("recordings", { ...drafts.recordings!, enabled: false, default_days: 50 })).toBeNull();
  });

  it("shows the trace size limit in gigabytes and writes it back in bytes", () => {
    expect(gigabytesOf(policy.limits.sip_traces_max_bytes)).toBe(1);
    expect(bytesOfGigabytes(1)).toBe(policy.limits.sip_traces_max_bytes);
    expect(gigabytesOf(null)).toBeNull();
  });
});
