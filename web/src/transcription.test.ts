import { describe, expect, it } from "vitest";

import type { AiModel, Transcriber, TranscriberRoleDescription } from "./api/types";
import {
  MIN_SECRET_LENGTH,
  blankTranscriberForm,
  capabilityFor,
  formFor,
  modelsFor,
  parseEndpoint,
  transcriberProblem,
  transcriberSettings,
  transcriberWarning,
  type TranscriberForm,
} from "./transcription";

/** The form for a transcriber somebody else runs, which is what every transcriber was. */
const at = (endpoint: string, secret = ""): TranscriberForm => ({
  ...blankTranscriberForm(),
  kind: "endpoint",
  endpoint,
  secret,
});

/** The form for one this deployment runs, with a configured recogniser. */
const ours = (overrides: Partial<TranscriberForm> = {}): TranscriberForm => ({
  ...blankTranscriberForm(),
  kind: "hosted",
  speechToText: "a-recogniser-id",
  ...overrides,
});

/** `transcriberProblem` on a deployment that runs transcription, which is what the hosted cases are
 *  about. The endpoint cases pass `false`, which is a real assertion: the kind somebody else runs must be
 *  unaffected by whether the voice runtime is deployed. */
const problemHere = (form: TranscriberForm, hasStoredSecret = false) =>
  transcriberProblem(form, hasStoredSecret, true);

describe("a transcriber's address", () => {
  it("accepts wss anywhere and plain ws only to a loopback address written out", () => {
    for (const accepted of [
      "wss://transcribe.example.com/calls",
      "wss://transcribe.example.com",
      "ws://127.0.0.1:9100/calls",
      "ws://127.0.0.1",
      "ws://[::1]:9100/calls",
    ]) {
      expect(transcriberProblem(at(accepted), false, false), accepted).toBeNull();
    }
  });

  it("refuses plain ws to anything else, and says what to do instead", () => {
    // `localhost` is the one worth a case of its own: it reads as loopback and is a name, so it can be
    // made to resolve anywhere. The server refuses it for that reason and so does this.
    for (const refused of ["ws://transcribe.example.com/calls", "ws://localhost:9100/calls"]) {
      const problem = transcriberProblem(at(refused), false, false);
      expect(problem, refused).toContain("clear text");
      expect(problem, refused).toContain("wss://");
    }
  });

  it("refuses anything that is not a WebSocket address at all", () => {
    for (const refused of [
      "https://transcribe.example.com/calls",
      "transcribe.example.com",
      "wss://",
      "wss://user:pass@transcribe.example.com/calls",
      "wss://transcribe.example.com/calls/",
      "wss://transcribe.example.com/calls?call=1",
      "",
      "   ",
    ]) {
      expect(transcriberProblem(at(refused), false, false), refused).not.toBeNull();
    }
  });

  it("reads the host out of the authority, which is what the page shows as where a voice goes", () => {
    expect(parseEndpoint("wss://transcribe.example.com:443/calls")).toEqual({
      secure: true,
      host: "transcribe.example.com",
    });
    expect(parseEndpoint("ws://[::1]:9100/calls")).toEqual({ secure: false, host: "[::1]" });
    expect(parseEndpoint("not an address")).toBeNull();
  });
});

describe("a transcriber's secret", () => {
  it("is refused when it is too short to tell a stranger apart", () => {
    const problem = problemHere(at("wss://transcribe.example.com/calls", "short"));
    expect(problem).toContain(String(MIN_SECRET_LENGTH));
    // And the control: one long enough is accepted on the same address.
    expect(
      problemHere(at("wss://transcribe.example.com/calls", "s".repeat(MIN_SECRET_LENGTH))),
    ).toBeNull();
  });

  it("is not required to save, but not having one is warned about", () => {
    const form = at("wss://transcribe.example.com/calls");
    // Saveable: a transcriber still being set up legitimately has none yet.
    expect(problemHere(form)).toBeNull();
    // And warned about, because the consequence is that nothing is transcribed at all rather than that
    // something is less safe. That distinction is the whole reason this is a warning and not a refusal.
    const warning = transcriberWarning(form, false, null);
    expect(warning).toContain("refuse every transcript");
    expect(warning).toContain("will not be transcribed");
  });

  it("is not warned about once one is stored, or once one is typed", () => {
    const form = at("wss://transcribe.example.com/calls");
    expect(transcriberWarning(form, true, "endpoint")).toBeNull();
    expect(transcriberWarning(at(form.endpoint, "a-long-enough-secret"), false, null)).toBeNull();
  });

  it("is sent as null when blank, so a save that changes the address keeps the credential", () => {
    // The field cannot be prefilled — there is no way to read a secret back — so a blank one has to mean
    // "leave it alone". Sending "" would clear the credential of anybody correcting a typo in the host.
    expect(transcriberSettings(at("wss://transcribe.example.com/v2/calls"))).toEqual({
      kind: "endpoint",
      endpoint: "wss://transcribe.example.com/v2/calls",
      secret: null,
    });
    expect(
      transcriberSettings(at("wss://transcribe.example.com/v2/calls", "  a-new-secret-value  ")),
    ).toEqual({
      kind: "endpoint",
      endpoint: "wss://transcribe.example.com/v2/calls",
      secret: "a-new-secret-value",
    });
  });

  it("is never prefilled from what is stored", () => {
    const stored: Transcriber = {
      kind: "endpoint",
      endpoint: "wss://transcribe.example.com/calls",
      host: "transcribe.example.com",
      protected: true,
      has_secret: true,
      roles: [],
      created_at: "2026-10-05T09:00:00Z",
      updated_at: "2026-10-05T09:00:00Z",
    };
    expect(formFor(stored)).toEqual({
      kind: "endpoint",
      endpoint: "wss://transcribe.example.com/calls",
      secret: "",
      speechToText: "",
      localSpeechToText: "",
      languageModel: "",
    });
    expect(blankTranscriberForm()).toEqual({
      kind: "endpoint",
      endpoint: "",
      secret: "",
      speechToText: "",
      localSpeechToText: "",
      languageModel: "",
    });
  });
});

describe("a transcriber this deployment runs", () => {
  it("is what a new form starts on where the deployment can run one, and not where it cannot", () => {
    // Starting on the kind that keeps the audio on this machine means sending it elsewhere is something
    // an administrator chooses rather than something they have to notice and undo.
    expect(blankTranscriberForm(true).kind).toBe("hosted");
    // And never where nothing runs it: a form starting on a kind that cannot be saved opens on a refusal.
    expect(blankTranscriberForm(false).kind).toBe("endpoint");
  });

  it("needs no address and no secret, and is refused where nothing runs it", () => {
    expect(problemHere(ours())).toBeNull();
    const refused = transcriberProblem(ours(), false, false);
    expect(refused).toContain("runs no transcription");
    // THE POSITIVE CONTROL for that refusal: it is about the deployment and not about the form, so the
    // same form has to be accepted where a runtime is configured — without this the assertion above
    // passes against a build that refuses every hosted transcriber there is.
    expect(problemHere(ours())).toBeNull();
    // And a transcriber somebody else runs is unaffected either way, which is the whole of "a deployment
    // without the voice overlay behaves exactly as before".
    expect(transcriberProblem(at("wss://transcribe.example.com/calls"), false, false)).toBeNull();
  });

  it("hears the call with exactly one recogniser", () => {
    expect(problemHere(ours({ speechToText: "", localSpeechToText: "" }))).toContain(
      "what hears the call",
    );
    expect(problemHere(ours({ localSpeechToText: "small" }))).toContain("not two");
    // The controls: either one on its own.
    expect(problemHere(ours())).toBeNull();
    expect(problemHere(ours({ speechToText: "", localSpeechToText: "small" }))).toBeNull();
  });

  it("refuses a local model identifier that is not one", () => {
    expect(problemHere(ours({ speechToText: "", localSpeechToText: "two words" }))).toContain(
      "no spaces",
    );
    expect(
      problemHere(ours({ speechToText: "", localSpeechToText: "s".repeat(200) })),
    ).toContain("at most");
  });

  it("sends only the fields its kind has, so changing kind is not a refusal", () => {
    // The server refuses an address on one it runs and a recogniser on one somebody else runs, so a form
    // that posted the other kind's leftovers would turn every kind change into an error.
    expect(
      transcriberSettings({
        ...ours({ languageModel: "a-model-id" }),
        endpoint: "wss://left.example.com/over",
        secret: "a-secret-left-over-too",
      }),
    ).toEqual({
      kind: "hosted",
      speech_to_text: "a-recogniser-id",
      local_speech_to_text: null,
      language_model: "a-model-id",
    });
    expect(
      transcriberSettings({ ...at("wss://transcribe.example.com/calls"), speechToText: "left-over" }),
    ).toEqual({
      kind: "endpoint",
      endpoint: "wss://transcribe.example.com/calls",
      secret: null,
    });
  });

  it("sends a local recogniser only when no configured one is chosen", () => {
    expect(
      transcriberSettings(ours({ speechToText: "", localSpeechToText: "  small  " })),
    ).toEqual({
      kind: "hosted",
      speech_to_text: null,
      local_speech_to_text: "small",
      language_model: null,
    });
  });

  it("warns that turning a transcriber into one it runs discards the stored secret", () => {
    // The consequence an administrator cannot undo by changing a field back: a hosted row holds no
    // secret, so saving this drops the one the current transcriber proves itself with.
    const warning = transcriberWarning(ours(), true, "endpoint");
    expect(warning).toContain("discards the secret");
    expect(warning).toContain("needs a new secret");
  });

  it("warns that no summaries are possible when no language model is chosen", () => {
    expect(transcriberWarning(ours(), false, "hosted")).toContain("without it");
    // And not once one is chosen.
    expect(transcriberWarning(ours({ languageModel: "a-model-id" }), false, "hosted")).toBeNull();
  });

  it("prefills the picker from what is stored, by id for a configured model and by name for a local one", () => {
    const base = {
      kind: "hosted" as const,
      protected: true,
      has_secret: false,
      created_at: "2026-10-05T09:00:00Z",
      updated_at: "2026-10-05T09:00:00Z",
    };
    const configured: Transcriber = {
      ...base,
      roles: [
        {
          role: "speech_to_text",
          id: "a-recogniser-id",
          name: "Own recogniser",
          is_local: false,
          sends: "both parties' voices",
        },
        {
          role: "language_model",
          id: "a-model-id",
          name: "Own model",
          is_local: false,
          sends: "the finished transcript",
        },
      ],
    };
    expect(formFor(configured)).toEqual({
      kind: "hosted",
      endpoint: "",
      secret: "",
      speechToText: "a-recogniser-id",
      localSpeechToText: "",
      languageModel: "a-model-id",
    });
    const local: Transcriber = {
      ...base,
      roles: [
        {
          role: "speech_to_text",
          name: "small",
          is_local: true,
          sends: "nothing beyond this machine",
        },
      ],
    };
    // The local half, and the configured half left empty: filling the wrong one would be an edit that
    // silently cleared a job nobody touched.
    expect(formFor(local)).toEqual({
      kind: "hosted",
      endpoint: "",
      secret: "",
      speechToText: "",
      localSpeechToText: "small",
      languageModel: "",
    });
  });
});

describe("the models a job of a hosted transcriber may use", () => {
  const model = (
    id: string,
    capability: AiModel["capability"],
    provider_kind: AiModel["provider_kind"],
  ): AiModel =>
    ({
      id,
      name: id,
      capability,
      provider_id: "p",
      provider_name: "Own endpoint",
      provider_kind,
      provider_hosting: "local",
      endpoint_host: "127.0.0.1",
      endpoint_url: "http://127.0.0.1/v1",
      sends: "",
      model: id,
      language: null,
      created_at: "2026-10-05T09:00:00Z",
      updated_at: "2026-10-05T09:00:00Z",
    }) as AiModel;

  const role = (
    name: TranscriberRoleDescription["role"],
    kinds: AiModel["provider_kind"][],
  ): TranscriberRoleDescription => ({
    role: name,
    sends: "",
    sends_when_local: "",
    can_be_local: name === "speech_to_text",
    required: name === "speech_to_text",
    provider_kinds: kinds,
  });

  it("maps a job to the capability that serves it", () => {
    // Pins the mapping so a rename on either side is caught. It deliberately does **not** claim more
    // than that: swapping the underscore for a hyphen gives the same answer for both of today's jobs, so
    // this test cannot tell the two implementations apart and was never going to.
    expect(capabilityFor("speech_to_text")).toBe("speech-to-text");
    expect(capabilityFor("language_model")).toBe("language-model");
  });

  it("offers only the models the server said can do the job", () => {
    const models = [
      model("a-recogniser", "speech-to-text", "openai-compatible"),
      model("another-recogniser", "speech-to-text", "deepgram"),
      model("a-voice-model", "text-to-speech", "openai-compatible"),
      model("a-language-model", "language-model", "anthropic"),
    ];
    // Filtered on the kinds the server named, not on a list written in the browser: an option whose only
    // outcome is a refusal is worse than no option.
    expect(
      modelsFor(models, role("speech_to_text", ["openai-compatible", "deepgram"])).map(
        (found) => found.id,
      ),
    ).toEqual(["a-recogniser", "another-recogniser"]);
    expect(
      modelsFor(models, role("speech_to_text", ["openai-compatible"])).map((found) => found.id),
    ).toEqual(["a-recogniser"]);
    expect(
      modelsFor(models, role("language_model", ["openai-compatible", "anthropic"])).map(
        (found) => found.id,
      ),
    ).toEqual(["a-language-model"]);
  });
});
