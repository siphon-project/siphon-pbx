// The form for a voice bot this PBX runs: the three jobs, and what is sent for each kind.
//
// Its own file rather than more cases in `voiceBot.test.ts`, because what is under test is a different
// thing: that one is about an address a caller's voice crosses, this one is about which of the
// organisation's providers do which job and about what the server is sent for each kind of bot.

import { describe, expect, it } from "vitest";
import type { VoiceBot } from "./api/types";
import {
  blankVoiceBotForm,
  MAX_LOCAL_MODEL_LENGTH,
  recogniserSource,
  type VoiceBotForm,
  voiceBotForm,
  voiceBotProblems,
  voiceBotSettings,
  voiceSource,
} from "./voiceBot";

/** A hosted form that raises nothing, so a case can spoil one choice at a time. */
const hosted: VoiceBotForm = {
  ...blankVoiceBotForm("hosted"),
  name: "Hosted assistant",
  languageModel: "11111111-1111-4111-8111-111111111111",
  speechToText: "22222222-2222-4222-8222-222222222222",
  voice: "33333333-3333-4333-8333-333333333333",
};

describe("a voice bot this PBX runs", () => {
  it("needs a model, something to hear with and something to speak with", () => {
    expect(voiceBotProblems(hosted, false)).toEqual([]);
    expect(voiceBotProblems({ ...hosted, languageModel: "" }, false).join(" ")).toContain(
      "language model",
    );
    expect(voiceBotProblems({ ...hosted, speechToText: "" }, false).join(" ")).toContain(
      "hears the caller",
    );
    expect(voiceBotProblems({ ...hosted, voice: "" }, false).join(" ")).toContain("voice the bot speaks");
  });

  it("needs no address and no secret, which is what an endpoint bot needs", () => {
    // The two kinds ask for entirely different things, and the refusals must not bleed across: a hosted
    // form with no address is complete, and an endpoint form with no address is not.
    expect(voiceBotProblems(hosted, false)).toEqual([]);
    const endpoint = { ...blankVoiceBotForm(), name: "Theirs" };
    expect(voiceBotProblems(endpoint, false).join(" ")).toContain("address the media engine should dial");
  });

  it("reads which source each swappable job is set to off the field that holds something", () => {
    expect(recogniserSource(hosted)).toBe("configured");
    expect(voiceSource(hosted)).toBe("configured");
    const local = { ...hosted, speechToText: "", localSpeechToText: "base", voice: "", localVoice: "af_heart" };
    expect(recogniserSource(local)).toBe("local");
    expect(voiceSource(local)).toBe("local");
    expect(voiceBotProblems(local, false)).toEqual([]);
  });

  it("refuses a local model's identifier that could not be one", () => {
    const local = { ...hosted, speechToText: "", localSpeechToText: "two words" };
    expect(voiceBotProblems(local, false).join(" ")).toContain("no spaces");
    const long = { ...hosted, voice: "", localVoice: "v".repeat(MAX_LOCAL_MODEL_LENGTH + 1) };
    expect(voiceBotProblems(long, false).join(" ")).toContain(`${MAX_LOCAL_MODEL_LENGTH} characters`);
    // The control: a plain identifier raises nothing.
    expect(voiceBotProblems({ ...hosted, voice: "", localVoice: "af_heart" }, false)).toEqual([]);
  });

  it("sends only the fields the chosen kind uses", () => {
    // **Not tidiness.** The server refuses an endpoint bot that names a model and a hosted bot that names
    // an address, so a value left over from switching the kind on the form would come back as a refusal an
    // administrator had no way to explain.
    const asHosted = voiceBotSettings({ ...hosted, endpoint: "wss://left.over.example.com/s", secret: "leftover-secret-value" });
    expect(asHosted).toEqual({
      name: "Hosted assistant",
      kind: "hosted",
      endpoint: null,
      secret: null,
      language_model: hosted.languageModel,
      speech_to_text: hosted.speechToText,
      local_speech_to_text: null,
      voice: hosted.voice,
      local_voice: null,
      context: "none",
      media: "engine_turns",
      audio: {},
    });
    const asEndpoint = voiceBotSettings({
      ...hosted,
      kind: "endpoint",
      endpoint: "wss://bot.example.com/stream",
      secret: "a-long-enough-secret",
    });
    expect(asEndpoint).toEqual({
      name: "Hosted assistant",
      kind: "endpoint",
      endpoint: "wss://bot.example.com/stream",
      secret: "a-long-enough-secret",
      language_model: null,
      speech_to_text: null,
      local_speech_to_text: null,
      voice: null,
      local_voice: null,
      context: "none",
      media: "engine_turns",
      audio: {},
      prepare_url: "",
      instance_domain: "",
      instance_network: [],
    });
  });

  it("sends a local job as the identifier and never beside a configured one", () => {
    const sent = voiceBotSettings({
      ...hosted,
      speechToText: "22222222-2222-4222-8222-222222222222",
      localSpeechToText: "base",
    });
    // Both fields held something; exactly one is sent, because a bot with two recognisers would be a call
    // whose audio went wherever the row was read first.
    expect(sent.local_speech_to_text).toBe("base");
    expect(sent.speech_to_text).toBeNull();
  });

  it("starts from a stored hosted bot with its local jobs recovered and its configured ones asked again", () => {
    // A role read back is a description, not an identifier — except a local one, whose name *is* the
    // identifier the runtime loads. So the local half comes back and the configured half is re-chosen,
    // which is the honest behaviour for a value that decides where a call's audio goes.
    const stored: VoiceBot = {
      id: "44444444-4444-4444-8444-444444444444",
      name: "Hosted assistant",
      kind: "hosted",
      is_protected: true,
      has_secret: false,
      roles: [
        {
          role: "language_model",
          name: "Own model",
          is_local: false,
          provider_name: "Own endpoint",
          endpoint_host: "models.example.com",
          sends: "what the caller said, as text",
        },
        {
          role: "speech_to_text",
          name: "base",
          is_local: true,
          sends: "nothing. This model runs inside the PBX's own voice runtime",
        },
      ],
      context: "none",
      context_sends: "what the server says it sends",
      media: "engine_turns",
      media_describes: "what the server says it does",
      audio: {},
      created_at: "2026-09-30T00:00:00Z",
      updated_at: "2026-09-30T00:00:00Z",
    };
    const form = voiceBotForm(stored);
    expect(form.kind).toBe("hosted");
    expect(form.localSpeechToText).toBe("base");
    expect(form.localVoice).toBe("");
    expect(form.endpoint).toBe("");
    expect(form.secret).toBe("");
    // And the caller may hand in the identifiers it does know, which is how the editor keeps a choice.
    expect(voiceBotForm(stored, { languageModel: "an-id" }).languageModel).toBe("an-id");
  });
});
