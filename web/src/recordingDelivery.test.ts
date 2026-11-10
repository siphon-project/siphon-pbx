import { describe, expect, it } from "vitest";

import type { RecordingUpload } from "./api/types";
import { canResend, receiverProblem, stateLabel, whyNotResent } from "./recordingDelivery";

const upload = (overrides: Partial<RecordingUpload>): RecordingUpload => ({
  call_id: "6f1d0c52-0000-4000-8000-000000000001",
  sip_call_id: "abc@example.invalid",
  call_started_at: "2026-11-10T10:00:00Z",
  state: "dead",
  attempts: 8,
  expected_parts: 1,
  next_attempt_at: "2026-11-10T10:00:00Z",
  last_error: "the receiver answered 503",
  last_status: 503,
  queued_at: "2026-11-10T10:01:00Z",
  delivered_at: null,
  audio_kept: true,
  ...overrides,
});

describe("receiverProblem", () => {
  it("accepts an https address with a token, and a stored token stands in for a typed one", () => {
    expect(receiverProblem("https://receiver.example.com/in", "token", false)).toBeNull();
    expect(receiverProblem("https://receiver.example.com/in", "", true)).toBeNull();
  });

  it("refuses what is plainly not a receiver, each beside the accepted form above", () => {
    expect(receiverProblem("", "token", false)).toMatch(/address/);
    expect(receiverProblem("ftp://receiver.example.com", "token", false)).toMatch(/https/);
    expect(receiverProblem("receiver.example.com/in", "token", false)).toMatch(/https/);
    expect(receiverProblem("https://receiver.example.com/in", "", false)).toMatch(/token/);
    expect(receiverProblem("https://receiver.example.com/in", "two words", false)).toMatch(/spaces/);
  });

  it("lets http through to the server, which says whether the network is one the operator named", () => {
    expect(receiverProblem("http://10.0.0.5:9000/in", "token", false)).toBeNull();
  });
});

describe("resending", () => {
  it("is offered for a given-up or delivered upload whose audio is kept", () => {
    expect(canResend(upload({ state: "dead" }))).toBe(true);
    expect(canResend(upload({ state: "delivered" }))).toBe(true);
    expect(whyNotResent(upload({ state: "dead" }))).toBeNull();
  });

  it("is not offered for a queued one or one whose audio is gone, and says why", () => {
    expect(canResend(upload({ state: "due" }))).toBe(false);
    expect(whyNotResent(upload({ state: "due" }))).toMatch(/queued/);
    expect(canResend(upload({ state: "dead", audio_kept: false }))).toBe(false);
    expect(whyNotResent(upload({ state: "dead", audio_kept: false }))).toMatch(/retention/);
  });

  it("names every state", () => {
    expect(
      (["awaiting_recordings", "due", "delivered", "dead"] as const).map(stateLabel),
    ).toEqual(["Waiting for the audio", "Queued", "Delivered", "Given up"]);
  });
});
