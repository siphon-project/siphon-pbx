import { describe, expect, it } from "vitest";
import type { CallLeg, CallRecord, LegOutcome, RecordedTraceEntry } from "./api/types";
import memberCalls from "./api/member-calls.fixture.json";
import handedOver from "./api/handed-over-trace.fixture.json";
import { RECORDED_ELSEWHERE, botReportWords, callFacts, callLine, callLegs, callLength, endedByWords, hangupCauseWords, callPath, flowVersionKey, legOutcome, missedByThem, outcomeSentence, outcomeView, placedBy, recordedBy, stepLabel } from "./callLog";
import type { Directory } from "./directory";
import type { Flow } from "./flow/model";

const directory: Directory = {
  loaded: true,
  extensions: [{ number: "201", name: "Alex Morgan", mailbox: "vm-201", holder: null, outbound_caller_id: null, outbound_flow_id: null, registration_allowed: true, do_not_disturb: false, withhold_caller_id: false, reject_anonymous: false, forwarding: { always: null, busy: null, no_answer: null, no_answer_seconds: 20 } }],
  prompts: [
    { id: "welcome", name: "Welcome", duration_ms: 4800, sample_rate: 8000, channels: 1, size_bytes: 38_444, created_at: "2026-09-01T09:00:00Z" },
  ],
  mailboxes: [
    { id: "office", name: "Office", greeting: null, max_message_secs: null, extension: null, members: [], email_delivery: "off" },
    { id: "vm-201", name: "Alex Morgan (201)", greeting: null, max_message_secs: null, extension: "201", members: [], email_delivery: "off" },
  ],
  schedules: [],
  toggles: [],
  featureCodes: [],
  queues: [],
  trunks: [],
  numbers: [],
  voiceBots: [],
  announcementEndpoints: [],
  providedVoiceBot: [],
  providedAnnouncementEndpoint: [],
  flows: [],
  transferDestinations: [],
};

const started = "2026-09-16T15:28:00Z";

// A call through a menu: a wrong key, then 1, then answered at the desk.
const answered: RecordedTraceEntry[] = [
  { at: "2026-09-16T15:28:00Z", node: "inbound", step: "entered", block: "inbound" },
  { at: "2026-09-16T15:28:00Z", node: "inbound", step: "left", port: "next", reason: "call to +15550100 from +15550142" },
  { at: "2026-09-16T15:28:00Z", node: "menu", step: "entered", block: "ivr_menu" },
  { at: "2026-09-16T15:28:06.5Z", node: "menu", step: "note", text: "pressed 7, no such option; attempt 1 of 3" },
  { at: "2026-09-16T15:28:09.250123456Z", node: "menu", step: "left", port: "option_1", reason: "pressed 1" },
  { at: "2026-09-16T15:28:09.250123456Z", node: "desk", step: "entered", block: "ring_extension" },
  { at: "2026-09-16T15:28:13.8Z", node: "desk", step: "connected", extension: "201" },
  { at: "2026-09-16T15:30:01Z", step: "finished", outcome: { outcome: "answered", by: "201" } },
];

const flow: Flow = {
  name: "Main line",
  nodes: [
    { id: "inbound", position: { x: 0, y: 0 }, block: { type: "inbound", numbers: ["+15550100"], ranges: [], catch_all: false } },
    {
      id: "menu",
      position: { x: 200, y: 0 },
      label: "Main menu",
      block: {
        type: "ivr_menu",
        prompt: "welcome",
        attempts: 3,
        response_timeout_ms: 5000,
        digit_timeout_ms: 3000,
        invalid_prompt: null,
        options: [{ port: "option_1", digits: "1" }],
      },
    },
    { id: "desk", position: { x: 400, y: 0 }, block: { type: "ring_extension", extension: "201", timeout_secs: 20 } },
  ],
  edges: [
    { from: "inbound", port: "next", to: "menu" },
    { from: "menu", port: "option_1", to: "desk" },
  ],
};

function record(overrides: Partial<CallRecord> = {}): CallRecord {
  return {
    id: "0b8f6c1e-2f55-4c43-9f0e-8d6c4f7b2a10",
    sip_call_id: "3c26700a1e91@192.0.2.10",
    dialled_number: "+15550100",
    caller_number: "+15550142",
    caller_name: "Test Caller",
    caller_extension: null,
    missed: null,
    flow_id: "5d0b7a4e-1c2f-4f7a-9d3b-6e8a2c1f0b94",
    flow_name: "Main line",
    flow_version: 3,
    started_at: started,
    ended_at: "2026-09-16T15:30:01Z",
    final_code: null,
    outcome: { outcome: "answered", by: "201" },
    trace: answered,
    legs: [],
    origin: "sip",
    api_token: null,
    trunk_id: null,
    trunk_name: null,
    answered_at: null,
    ended_by: null,
    hangup_sip_code: null,
    hangup_reason: null,
    direction: null,
    linked_call_id: null,
    caller_withheld: null,
    voice_bots: null,
    siprec: null,
    siprec_source: null,
    siprec_selected_by: null,
    legal_hold: null,
    ...overrides,
  };
}

describe("the call log", () => {
  it("names each outcome with the tone its pill takes", () => {
    expect(outcomeView({ outcome: "answered", by: "201" })).toEqual({ label: "answered", tone: "ok" });
    expect(outcomeView({ outcome: "answered_by_bot", bot: "bot-1" })).toEqual({ label: "answered by a bot", tone: "ok" });
    expect(outcomeView({ outcome: "voicemail_left", mailbox: "office", duration_ms: 4800 })).toEqual({
      label: "voicemail left",
      tone: "live",
    });
    expect(outcomeView({ outcome: "no_message_left", mailbox: "office" })).toEqual({
      label: "no message left",
      tone: "idle",
    });
    expect(outcomeView({ outcome: "hung_up", node: "bye" })).toEqual({ label: "hung up", tone: "idle" });
    expect(outcomeView({ outcome: "caller_hung_up", node: "menu" })).toEqual({ label: "caller hung up", tone: "warn" });
    expect(outcomeView({ outcome: "flow_error", node: "desk", message: "no phone" })).toEqual({ label: "flow error", tone: "crit" });
    expect(outcomeView({ outcome: "rejected", node: "no", cause: "not_allowed" })).toEqual({ label: "rejected", tone: "warn" });
    const anonymous = { outcome: "anonymous_rejected", node: "desk", extension: "201" } as const;
    expect(outcomeView(anonymous)).toEqual({ label: "rejected", tone: "warn" });
    expect(outcomeSentence(anonymous, directory)).toBe("Extension 201 rejects anonymous callers, and the caller withheld their number.");
  });

  it("keeps an outcome it does not know readable instead of failing", () => {
    const later = { outcome: "parked_elsewhere" } as unknown as CallRecord["outcome"];
    expect(outcomeView(later)).toEqual({ label: "parked elsewhere", tone: "idle" });
    expect(outcomeSentence(later, directory)).toBe("The call ended: parked elsewhere.");
  });

  it("says a voice bot transferred the call, and where to", () => {
    const cold = { outcome: "transferred", to: "support", mode: "cold" } as const;
    expect(outcomeView(cold)).toEqual({ label: "transferred", tone: "ok" });
    expect(outcomeSentence(cold, directory)).toBe("The voice bot transferred the call to support, and it was answered.");
    expect(outcomeSentence({ ...cold, mode: "refer" }, directory)).toBe(
      "The voice bot transferred the call to support, and the caller's side placed it.",
    );
  });

  it("says how a warm transfer's consult went, a decline apart from a phone nobody answered", () => {
    expect(outcomeSentence({ outcome: "transferred", to: "manager", mode: "warm" }, directory)).toBe(
      "The voice bot asked manager first, who took the call.",
    );
    const at = "2026-10-27T09:00:00Z";
    const path = callPath(
      [
        { at, node: "talk", step: "entered", block: "voice_bot" },
        {
          at,
          node: "talk",
          step: "transfer",
          to: "manager",
          mode: "warm",
          verdict: "declined",
          reason: "in a meeting",
          consult: { answered: true, accepted: false },
        },
        {
          at,
          node: "talk",
          step: "transfer",
          to: "manager",
          mode: "warm",
          verdict: "no_answer",
          consult: { answered: false, accepted: false },
        },
      ],
      at,
    );
    expect(path.steps[0]?.notes.map((note) => note.text)).toEqual([
      "warm transfer to manager: declined (in a meeting); the destination answered and did not accept",
      "warm transfer to manager: no answer; the destination never answered",
    ]);
  });

  it("keeps every transfer a bot asked for on the step it was asked from, refused ones included", () => {
    const at = "2026-10-27T09:00:00Z";
    const path = callPath(
      [
        { at, node: "talk", step: "entered", block: "voice_bot" },
        { at, node: "talk", step: "transfer", to: "billing", mode: "cold", verdict: "refused", reason: "not listed" },
        { at, node: "talk", step: "transfer", to: "support", mode: "cold", verdict: "no_answer" },
      ],
      at,
    );
    expect(path.steps).toHaveLength(1);
    expect(path.steps[0]?.notes.map((note) => note.text)).toEqual([
      "cold transfer to billing: refused (not listed)",
      "cold transfer to support: no answer",
    ]);
  });

  it("says which queue a caller joined and how the wait ended, on the step they waited in", () => {
    const at = "2026-10-27T09:00:00Z";
    const path = callPath(
      [
        { at, node: "queue", step: "entered", block: "queue" },
        { at, node: "queue", step: "joined_queue", queue: "q1", name: "Sales" },
        { at, node: "queue", step: "left_queue", queue: "q1", result: "abandoned" },
      ],
      at,
    );
    expect(path.steps).toHaveLength(1);
    expect(path.steps[0]?.notes.map((note) => note.text)).toEqual([
      "joined the queue Sales",
      "left the queue: the caller hung up while waiting",
    ]);
  });

  it("says how a call ended with the names the directory has", () => {
    expect(outcomeSentence({ outcome: "answered", by: "201" }, directory)).toBe("Answered by 201 Alex Morgan.");
    expect(outcomeSentence({ outcome: "answered", by: "299" }, directory)).toBe("Answered by 299.");
    expect(outcomeSentence({ outcome: "voicemail_left", mailbox: "office", duration_ms: 4800 }, directory)).toBe(
      "Left a 4.8 s message in Office.",
    );
    expect(outcomeSentence({ outcome: "no_message_left", mailbox: "office" }, directory)).toBe(
      "Reached Office and left no message.",
    );
    expect(outcomeSentence({ outcome: "hung_up", node: "bye" }, directory)).toBe("The flow hung up.");
    expect(outcomeSentence({ outcome: "caller_hung_up" }, directory)).toBe("The caller hung up before the flow finished.");
    expect(outcomeSentence({ outcome: "flow_error", message: "output busy is not connected" }, directory)).toBe(
      "The flow could not continue: output busy is not connected.",
    );
    expect(outcomeSentence({ outcome: "rejected", node: "no", cause: "not_allowed" }, directory)).toBe(
      "The flow refused the call: not allowed.",
    );
    expect(outcomeSentence({ outcome: "rejected", node: "no", cause: "busy" }, directory)).toBe(
      "The flow refused the call: busy.",
    );
  });

  it("turns a trace into the blocks the call passed through, with offsets, ports, reasons and notes", () => {
    expect(callPath(answered, started)).toEqual({
      steps: [
        {
          node: "inbound",
          block: "inbound",
          offset_ms: 0,
          left: { port: "next", reason: "call to +15550100 from +15550142", offset_ms: 0 },
          connected: null,
          notes: [],
        },
        {
          node: "menu",
          block: "ivr_menu",
          offset_ms: 0,
          left: { port: "option_1", reason: "pressed 1", offset_ms: 9250 },
          connected: null,
          notes: [{ text: "pressed 7, no such option; attempt 1 of 3", offset_ms: 6500 }],
        },
        {
          node: "desk",
          block: "ring_extension",
          offset_ms: 9250,
          left: null,
          connected: { extension: "201", offset_ms: 13_800 },
          notes: [],
        },
      ],
      flows: [],
      finished: { outcome: { outcome: "answered", by: "201" }, offset_ms: 121_000 },
    });
  });

  it("lists a block once for every time the call entered it, and ends where the flow failed", () => {
    const failed: RecordedTraceEntry[] = [
      { at: started, node: "menu", step: "entered", block: "ivr_menu" },
      { at: "2026-09-16T15:28:05Z", node: "menu", step: "left", port: "no_input", reason: "no key pressed after 3 attempts" },
      { at: "2026-09-16T15:28:05Z", node: "menu", step: "entered", block: "ivr_menu" },
      {
        at: "2026-09-16T15:28:05.25Z",
        node: "menu",
        step: "finished",
        outcome: { outcome: "flow_error", node: "menu", message: "output no_input is not connected" },
      },
    ];
    const path = callPath(failed, started);
    expect(path.steps.map((step) => [step.node, step.offset_ms, step.left?.port ?? null])).toEqual([
      ["menu", 0, "no_input"],
      ["menu", 5000, null],
    ]);
    expect(path.finished?.offset_ms).toBe(5250);
  });

  it("keeps a note that names no block with the block the call was last in", () => {
    const path = callPath(
      [
        { at: started, node: "desk", step: "entered", block: "ring_extension" },
        { at: "2026-09-16T15:28:04Z", node: "desk", step: "connected", extension: "201" },
        { at: "2026-09-16T15:28:30Z", step: "note", text: "this step could not be carried out: hold is not available" },
      ],
      started,
    );
    expect(path.steps).toHaveLength(1);
    expect(path.steps[0]?.notes).toEqual([{ text: "this step could not be carried out: hold is not available", offset_ms: 30_000 }]);
    expect(path.finished).toBeNull();
  });

  it("starts a step for a block it saw leave without entering, and never reads a time before the call as negative", () => {
    const path = callPath([{ at: "2026-09-16T15:27:59.9Z", node: "hours", step: "left", port: "outside", reason: "closed" }], started);
    expect(path.steps).toEqual([
      { node: "hours", block: null, offset_ms: 0, left: { port: "outside", reason: "closed", offset_ms: 0 }, connected: null, notes: [] },
    ]);
  });

  it("names a step from the flow version when it is known, and by its node id when it is not", () => {
    const [inbound, menu, desk] = callPath(answered, started).steps;
    expect(inbound && stepLabel(inbound, flow, directory)).toEqual({
      title: "+15550100",
      kind: "Inbound number",
      family: "start",
      icon: "inbound",
      leftBy: "next",
    });
    expect(menu && stepLabel(menu, flow, directory)).toEqual({
      title: "Main menu",
      kind: "IVR menu",
      family: "prompt",
      icon: "keypad",
      leftBy: "1 · option 1",
    });
    expect(desk && stepLabel(desk, flow, directory)).toEqual({
      title: "201 Alex Morgan",
      kind: "Ring extension",
      family: "people",
      icon: "phone",
      leftBy: null,
    });
    // The flow was deleted: the node id, and the kind the trace wrote down.
    expect(menu && stepLabel(menu, null, directory)).toEqual({
      title: "menu",
      kind: "IVR menu",
      family: "prompt",
      icon: "keypad",
      leftBy: "option 1",
    });
    // A block the version no longer has, of a kind this UI does not know.
    expect(
      stepLabel({ node: "gone", block: "teleport", offset_ms: 0, left: null, connected: null, notes: [] }, flow, directory),
    ).toEqual({ title: "gone", kind: "teleport", family: "end", icon: "flows", leftBy: null });
  });

  it("names the leg the call arrived on by its SIP Call-ID", () => {
    expect(callLegs(record())).toEqual([
      { number: 1, direction: "inbound", sip_call_id: "3c26700a1e91@192.0.2.10", who: null, outcome: null, code: null },
    ]);
  });

  it("names every leg the call placed after the one it arrived on, in ring order", () => {
    const leg = (number: string, outcome: LegOutcome, code: number): CallLeg => ({
      leg_id: `leg-${number}`,
      kind: "branch",
      sip_call_id: `b2b-${number}@192.0.2.10`,
      target: `sip:${number}@192.0.2.20:5060`,
      aor: `sip:${number}@office.test`,
      extension_number: number,
      outcome,
      code,
      reason: null,
      started_at: "2026-09-16T15:27:01Z",
      ended_at: "2026-09-16T15:27:09Z",
    });
    expect(callLegs(record({ legs: [leg("201", "cancelled", 487), leg("202", "answered", 200)] }))).toEqual([
      { number: 1, direction: "inbound", sip_call_id: "3c26700a1e91@192.0.2.10", who: null, outcome: null, code: null },
      {
        number: 2,
        direction: "outbound",
        sip_call_id: "b2b-201@192.0.2.10",
        who: "extension 201",
        outcome: "cancelled",
        code: 487,
      },
      {
        number: 3,
        direction: "outbound",
        sip_call_id: "b2b-202@192.0.2.10",
        who: "extension 202",
        outcome: "answered",
        code: 200,
      },
    ]);
  });

  it("names a leg to a carrier by the number it rang, since no extension of ours owns it", () => {
    const legs = callLegs(
      record({
        legs: [
          {
            leg_id: "leg-1",
            kind: "branch",
            sip_call_id: "b2b-1@192.0.2.10",
            target: "sip:+15550177@carrier.test",
            aor: null,
            extension_number: null,
            outcome: "rejected",
            code: 404,
            reason: "Not Found",
            started_at: "2026-09-16T15:27:01Z",
            ended_at: "2026-09-16T15:27:02Z",
          },
        ],
      }),
    );
    expect(legs).toHaveLength(2);
    expect(legs[1]?.who).toBe("+15550177");
    expect(legs[1]?.outcome).toBe("rejected");
  });

  it("says what became of each leg in words an operator reads, and never confuses a cancel with a refusal", () => {
    expect(legOutcome("cancelled")).toBe("cancelled");
    expect(legOutcome("rejected")).toBe("refused by the far end");
    expect(legOutcome("timeout")).toBe("rang out");
    expect(legOutcome("answered")).toBe("answered");
    expect(legOutcome("unsent")).toBe("never reached the network");
    expect(legOutcome("ringing")).toBe("still ringing when the call ended");
    // A value a later release records still reads as something rather than as nothing.
    expect(legOutcome("other")).toBe("ended");
  });

  it("shows no inbound leg for a call this PBX placed, and no Call-ID twice", () => {
    const placedLeg = (sipCallId: string, extension: string | null): CallLeg => ({
      leg_id: `leg-${sipCallId}`,
      kind: "branch",
      sip_call_id: sipCallId,
      target: "sip:+15550177@carrier.test",
      aor: null,
      extension_number: extension,
      outcome: "answered",
      code: 200,
      reason: null,
      started_at: "2026-09-16T15:27:01Z",
      ended_at: "2026-09-16T15:27:09Z",
    });
    // The call's own Call-ID is the leg the PBX placed, which the record also lists as that leg; the leg the
    // owning node placed to the carrier is a second Call-ID.
    const placed = record({
      origin: "api",
      sip_call_id: "b2b-hop@192.0.2.10",
      legs: [placedLeg("b2b-hop@192.0.2.10", null), placedLeg("carrier-leg@192.0.2.11", null)],
    });
    const legs = callLegs(placed);
    expect(legs.map((leg) => leg.direction)).toEqual(["outbound", "outbound"]);
    expect(legs.map((leg) => leg.sip_call_id)).toEqual(["b2b-hop@192.0.2.10", "carrier-leg@192.0.2.11"]);
    expect(legs.map((leg) => leg.number)).toEqual([1, 2]);
    // The positive control: the same legs on a call that arrived over SIP keep the inbound leg first.
    const rungIn = callLegs(record({ origin: "sip", sip_call_id: "caller@192.0.2.10", legs: placed.legs }));
    expect(rungIn.map((leg) => leg.direction)).toEqual(["inbound", "outbound", "outbound"]);
    expect(rungIn[0]?.sip_call_id).toBe("caller@192.0.2.10");
    // A recording session another PBX sent also arrived: its own Call-ID is the leg.
    expect(callLegs(record({ origin: "siprec", legs: [] }))).toHaveLength(1);
  });

  it("shows only the leg it arrived on for a call that placed none", () => {
    // Every call that rang nobody, and every call recorded before legs were kept.
    expect(callLegs(record({ legs: [] }))).toHaveLength(1);
  });

  it("measures a call from start to end", () => {
    expect(callLength(record())).toBe(121_000);
    expect(callLength(record({ ended_at: "2026-09-16T15:27:00Z" }))).toBe(0);
  });

  it("names the API token that asked for a call it placed, and the extension it rang first", () => {
    const api = { origin: "api" as const, api_token: { id: null, name: "Backend" } };
    expect(placedBy(record(api))).toBe("API token Backend");
    expect(placedBy(record({ ...api, caller_extension: "201" }))).toBe("API token Backend, from extension 201");
    // The control: the same extension on a call its phone placed is the extension alone.
    expect(placedBy(record({ caller_extension: "201" }))).toBe("extension 201");
  });
});

describe("a member's call log", () => {
  // Written by the API's own test from what it answered a member (crates/siphon-pbx-api/tests/api.rs), so a
  // field renamed on one side fails here rather than showing every call as missed, or none.
  const calls = memberCalls as CallRecord[];
  const byCallId = (sipCallId: string): CallRecord => {
    const found = calls.find((call) => call.sip_call_id === sipCallId);
    if (!found) throw new Error(`the fixture has no call ${sipCallId}`);
    return found;
  };

  it("reads a recording session another PBX sent as the server emits it", () => {
    const session = byCallId("siprec@example.invalid");
    expect(session.origin).toBe("siprec");
    expect(outcomeView(session.outcome)).toEqual({ label: "recorded from another PBX", tone: "ok" });
    expect(session.siprec_source).toBe("192.0.2.20");
    expect(callFacts(session)).toContainEqual({ label: "Recorded by", value: "192.0.2.20" });
    expect(session.siprec_selected_by).toBe("+15550100002");
    expect(callFacts(session)).toContainEqual({ label: "Selected by number", value: "+15550100002" });
    expect(callFacts(session)).toContainEqual({ label: "Participant", value: "Alice (sip:+15550100001@example.test)" });
    expect(callFacts(session)).toContainEqual({ label: "Participant", value: "sip:+15550100002@example.test" });
  });
  const placed = byCallId("placed@example.invalid");
  const group = byCallId("group@example.invalid");

  it("reads the call their phone placed as theirs and not missed", () => {
    expect(placed.caller_extension).toBe("201");
    expect(placedBy(placed)).toBe("extension 201");
    expect(missedByThem(placed)).toBe(false);
  });

  it("reads a group call a colleague answered as missed, with only their own leg", () => {
    expect(missedByThem(group)).toBe(true);
    expect(placedBy(group)).toBe("+15550142");
    expect(group.legs.map((leg) => leg.extension_number)).toEqual(["201"]);
    expect(callLegs(group).map((leg) => leg.who)).toEqual([null, "extension 201"]);
  });

  it("says nothing about who missed a call in an administrator's log", () => {
    expect(missedByThem(record())).toBe(false);
    expect(missedByThem(record({ missed: false }))).toBe(false);
    expect(placedBy(record({ caller_number: "" }))).toBe("unknown");
  });
});

describe("a recording session another PBX sent", () => {
  it("names its caller, or says it was recorded elsewhere rather than unknown", () => {
    expect(placedBy(record({ origin: "siprec", caller_number: "610" }))).toBe("610");
    expect(placedBy(record({ origin: "siprec", caller_number: "" }))).toBe(RECORDED_ELSEWHERE);
  });

  it("says which address recorded it when nobody was named, and keeps the old words only without one", () => {
    expect(placedBy(record({ origin: "siprec", caller_number: "", siprec_source: "192.0.2.20" }))).toBe(
      "recorded by 192.0.2.20",
    );
    // A caller who was named still wins over the address.
    expect(placedBy(record({ origin: "siprec", caller_number: "610", siprec_source: "192.0.2.20" }))).toBe("610");
    expect(recordedBy(null)).toBe(RECORDED_ELSEWHERE);
    expect(recordedBy("192.0.2.20")).toBe("recorded by 192.0.2.20");
  });

  it("shows the source as a fact of a recording session, and leaves it out without one or for another call", () => {
    expect(callFacts(record({ origin: "siprec", siprec_source: "192.0.2.20" }))).toEqual([
      { label: "Recorded by", value: "192.0.2.20" },
    ]);
    expect(callFacts(record({ origin: "siprec", siprec_source: null }))).toEqual([]);
  });

  it("shows the number that selected the organisation after the source, and nothing for a session named by domain", () => {
    expect(
      callFacts(record({ origin: "siprec", siprec_source: "192.0.2.20", siprec_selected_by: "+15550100001" })),
    ).toEqual([
      { label: "Recorded by", value: "192.0.2.20" },
      { label: "Selected by number", value: "+15550100001" },
    ]);
    // The positive control above is what makes this absence mean something: the same call by domain.
    expect(
      callFacts(record({ origin: "siprec", siprec_source: "192.0.2.20", siprec_selected_by: null })),
    ).toEqual([{ label: "Recorded by", value: "192.0.2.20" }]);
    expect(callFacts(record({ origin: "sip", siprec_selected_by: "+15550100001" }))).toEqual([]);
    expect(callFacts(record({ origin: "sip", siprec_source: null }))).toEqual([]);
  });

  it("draws no arrow to a party nobody named, and keeps the arrow when one was", () => {
    expect(callLine("610", "")).toBe("610");
    expect(callLine("610", "611")).toBe("610 → 611");
  });

  it("shows a participant by whatever it named and skips one that named nothing", () => {
    const session = record({
      origin: "siprec",
      siprec: {
        session_id: "c2Vzc2lvbg==",
        participants: [
          { participant_id: "p-a", aor: "", name: null },
          { participant_id: "p-b", aor: "sip:610@example.test", name: null },
          { participant_id: "p-c", aor: "", name: "Front desk" },
        ],
        streams: [],
        participant_stream: [],
      },
    });
    expect(callFacts(session).filter((fact) => fact.label === "Participant")).toEqual([
      { label: "Participant", value: "sip:610@example.test" },
      { label: "Participant", value: "Front desk" },
    ]);
  });
});

describe("the facts a call kept for a recording's receiver", () => {
  it("lists each one the record has, in the words an operator reads", () => {
    const facts = callFacts(
      record({
        direction: "inbound",
        caller_withheld: true,
        trunk_id: "t1",
        trunk_name: "Carrier",
        answered_at: "2026-09-16T15:28:04.5Z",
        ended_by: "bot",
        voice_bots: [{ id: "b1", name: "Front desk", report: { kind: "chose", option: "sales" } }],
      }),
    );
    expect(facts).toEqual([
      { label: "Direction", value: "inbound" },
      { label: "Caller ID", value: "withheld" },
      { label: "Came in on", value: "Carrier" },
      { label: "Answered", value: "after 4.5 s" },
      { label: "Ended by", value: "the voice bot" },
      { label: "Voice bot", value: "Front desk chose sales" },
    ]);
  });

  it("says the status and reason a call ended with, and nothing for a call that kept none", () => {
    expect(callFacts(record({ hangup_sip_code: 486, hangup_reason: "rejected" }))).toEqual([
      { label: "Hangup cause", value: "Rejected (486 Busy Here)" },
    ]);
    expect(callFacts(record({ hangup_reason: "bye" }))).toEqual([{ label: "Hangup cause", value: "Hung up (BYE)" }]);
    expect(callFacts(record())).toEqual([]);
  });

  it("words a hangup cause as the reason and then the status, whatever is missing", () => {
    expect(hangupCauseWords(null, "bye")).toBe("Hung up (BYE)");
    expect(hangupCauseWords(487, "cancelled")).toBe("Cancelled (487 Request Terminated)");
    expect(hangupCauseWords(503, "failed")).toBe("Failed (503 Service Unavailable)");
    expect(hangupCauseWords(499, "some_new_word")).toBe("Some new word (499)");
    expect(hangupCauseWords(480, null)).toBe("480 Temporarily Unavailable");
    expect(hangupCauseWords(null, "transfer_failed")).toBe("Transfer failed");
    expect(hangupCauseWords(null, null)).toBeNull();
  });

  it("shows nothing for a call recorded before they were kept, and a caller who did not withhold is a value", () => {
    // The control for the test above: nothing recorded is nothing shown, never a default that looks like a fact.
    expect(callFacts(record())).toEqual([]);
    expect(callFacts(record({ caller_withheld: false }))).toEqual([{ label: "Caller ID", value: "shown" }]);
  });

  it("names who took part in a recording session another PBX sent, and only then", () => {
    const session = record({
      origin: "siprec",
      flow_id: null,
      flow_name: null,
      outcome: { outcome: "siprec_recorded" },
      siprec: {
        session_id: "c2Vzc2lvbg==",
        participants: [
          { participant_id: "p-a", aor: "sip:+15550100001@example.test", name: "Alice" },
          { participant_id: "p-b", aor: "sip:+15550100002@example.test", name: null },
        ],
        streams: [],
        participant_stream: [],
      },
    });
    expect(callFacts(session)).toEqual([
      { label: "Participant", value: "Alice (sip:+15550100001@example.test)" },
      { label: "Participant", value: "sip:+15550100002@example.test" },
    ]);
    expect(outcomeView(session.outcome)).toEqual({ label: "recorded from another PBX", tone: "ok" });
    expect(outcomeSentence(session.outcome, { extensions: [], mailboxes: [] } as never)).toMatch(/SIPREC/);
  });

  it("does not call the trunk of an API-placed call the one it came in on", () => {
    expect(callFacts(record({ origin: "api", trunk_name: "Carrier" }))).toEqual([]);
  });

  it("says each report a bot can make, and that a bot which was never heard from said nothing", () => {
    expect(botReportWords({ kind: "finished" })).toBe("finished the conversation");
    expect(botReportWords({ kind: "failed", reason: "no socket" })).toBe("failed: no socket");
    expect(botReportWords({ kind: "transferred", to: "support", mode: "cold" })).toBe(
      "transferred the caller to support (cold)",
    );
    expect(botReportWords(null)).toBe("reported nothing");
    expect(callFacts(record({ voice_bots: [{ id: "b1", name: null, report: null }] }))).toEqual([
      { label: "Voice bot", value: "a bot that is gone reported nothing" },
    ]);
  });

  it("does not pin a bridged call's hang-up on the caller", () => {
    expect(endedByWords("caller")).toBe("the caller");
    expect(endedByWords("bridged_party")).not.toBe(endedByWords("caller"));
  });

  it("reads the facts the server emitted for a call a bot ended", () => {
    const calls = memberCalls as CallRecord[];
    const emitted = calls.find((call) => call.sip_call_id === "bot@example.invalid");
    if (!emitted) throw new Error("the fixture has no call bot@example.invalid");
    expect(callFacts(emitted)).toEqual([
      { label: "Direction", value: "inbound" },
      { label: "Caller ID", value: "withheld" },
      { label: "Answered", value: "after 2 s" },
      { label: "Ended by", value: "the voice bot" },
      { label: "Voice bot", value: "a bot that is gone failed: the bot closed its connection" },
      { label: "Translated", value: "for 42 s, ended: ws_closed" },
    ]);
  });

  it("shows a call that was never translated with no translation fact at all", () => {
    expect(callFacts(record()).some((fact) => fact.label === "Translated")).toBe(false);
    expect(callFacts(record({ translated_secs: 0, translation_end_reason: "refused" }))).toContainEqual({
      label: "Translated",
      value: "for 0 s, ended: refused",
    });
  });
});

describe("a call handed from one flow to another", () => {
  // The record the executor wrote for a call that came in on one flow and was handed to a department's.
  const trace = handedOver.trace as RecordedTraceEntry[];

  it("names the flow each block belongs to, and none for the flow the call entered", () => {
    const path = callPath(trace, handedOver.started_at);
    expect(path.steps.map((step) => [step.node, step.flow?.id ?? null, step.flow?.version ?? null])).toEqual([
      ["in", null, null],
      ["hand_over", null, null],
      ["in", handedOver.flow, handedOver.version],
      ["department_prompt", handedOver.flow, handedOver.version],
      ["end:department_prompt:next", handedOver.flow, handedOver.version],
    ]);
    expect(path.flows).toEqual([{ id: handedOver.flow, version: handedOver.version }]);
    expect(path.finished?.outcome).toEqual({ outcome: "hung_up", node: "end:department_prompt:next" });
  });

  it("keeps a left line with the block it left, even where both flows call their entry the same", () => {
    const path = callPath(trace, handedOver.started_at);
    expect(path.steps.map((step) => step.left?.port ?? null)).toEqual(["next", null, "next", "next", null]);
  });

  it("reads a record made before flows could hand a call over exactly as it did, naming no other flow", () => {
    const before = callPath(answered, started);
    expect(before.flows).toEqual([]);
    expect(before.steps.every((step) => !("flow" in step))).toBe(true);
  });

  it("labels a block with the flow it belongs to, so the same node id is not read in the wrong flow", () => {
    const path = callPath(trace, handedOver.started_at);
    const entry: Flow = {
      name: "Main line",
      nodes: [
        { id: "in", position: { x: 0, y: 0 }, block: { type: "inbound", numbers: ["+15550100"], ranges: [], catch_all: false } },
        { id: "hand_over", position: { x: 0, y: 0 }, block: { type: "go_to_flow", flow: handedOver.flow } },
      ],
      edges: [],
    };
    const department: Flow = {
      name: "Dutch line",
      nodes: [
        { id: "in", position: { x: 0, y: 0 }, block: { type: "inbound", numbers: [], ranges: [], catch_all: false } },
        { id: "department_prompt", position: { x: 0, y: 0 }, block: { type: "announcement", prompt: "welcome" } },
      ],
      edges: [],
    };
    const held: Record<string, Flow> = { [flowVersionKey({ id: handedOver.flow, version: handedOver.version })]: department };
    const titles = path.steps.map((step) => stepLabel(step, step.flow ? (held[flowVersionKey(step.flow)] ?? null) : entry, directory).title);
    expect(titles[3]).toBe("Welcome");
    // The department's entry is told apart from the first flow's, which names a number.
    expect(titles[0]).not.toBe(titles[2]);
  });
});
