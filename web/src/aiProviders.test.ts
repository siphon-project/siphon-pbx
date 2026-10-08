import { describe, expect, it } from "vitest";
import type { AiCapabilityDescription, AiModel, AiProvider, AiProviderKindDescription, AiVoice } from "./api/types";
import {
  type AiModelForm,
  type AiProviderForm,
  type AiVoiceForm,
  blankModelForm,
  blankProviderForm,
  blankVoiceForm,
  CAPABILITIES,
  capabilitiesOf,
  capabilityLabel,
  capabilityUrl,
  endpointOf,
  hostingLabel,
  HOSTINGS,
  isLoopbackHost,
  kindLabel,
  kindServes,
  MAX_PROMPT_TEXT_CHARS,
  mayCarryAKey,
  MODEL_CAPABILITIES,
  modelForm,
  modelProblems,
  modelSendsCallContent,
  modelSettings,
  needsAVoiceIdentifier,
  PROVIDER_KINDS,
  providerForm,
  providerProblems,
  providerSettings,
  speechUrl,
  takesALanguage,
  textProblems,
  usedWhen,
  voiceForm,
  voiceProblems,
  voiceSettings,
} from "./aiProviders";

/** The sentences the server sends for each capability, shortened here. What matters in these tests is
 *  which capability they belong to and whether they are marked as coming off a call, not their wording:
 *  the wording is the server's and this file must not hold a second copy of it. */
function speaks(): AiCapabilityDescription {
  return {
    capability: "text-to-speech",
    path: "/tts/bytes",
    sends: "the text you write for a prompt.",
    sends_call_content: false,
  };
}

function recognises(path: string): AiCapabilityDescription {
  return {
    capability: "speech-to-text",
    path,
    sends: "the recorded audio of every call a Transcribe step runs on.",
    sends_call_content: true,
  };
}

function reasons(path: string): AiCapabilityDescription {
  return {
    capability: "language-model",
    path,
    sends: "the text of a call's transcript.",
    sends_call_content: true,
  };
}

function drafts(path: string): AiCapabilityDescription {
  return {
    capability: "flow-copilot",
    path,
    sends: "what you type in the copilot, and this organisation's own directory.",
    sends_call_content: false,
  };
}

/** The catalogue as the API answers it: one kind whose model names the voice, two that take an
 *  identifier beside it, and the fourth that only serves a language model and the copilot. */
const KINDS: AiProviderKindDescription[] = [
  {
    kind: "cartesia",
    default_base_url: "https://api.cartesia.ai",
    capabilities: [speaks()],
    needs_a_voice_identifier: true,
  },
  {
    kind: "deepgram",
    default_base_url: "https://api.deepgram.com",
    capabilities: [{ ...speaks(), path: "/v1/speak" }, recognises("/v1/listen")],
    needs_a_voice_identifier: false,
  },
  {
    kind: "openai-compatible",
    default_base_url: "https://api.openai.com",
    capabilities: [
      { ...speaks(), path: "/v1/audio/speech" },
      recognises("/v1/audio/transcriptions"),
      reasons("/v1/chat/completions"),
      drafts("/v1/chat/completions"),
    ],
    needs_a_voice_identifier: true,
  },
  {
    kind: "anthropic",
    default_base_url: "https://api.anthropic.com",
    capabilities: [reasons("/v1/messages"), drafts("/v1/messages")],
    needs_a_voice_identifier: false,
  },
];

const hostedForm: AiProviderForm = {
  name: "Speech",
  kind: "cartesia",
  hosting: "cloud",
  baseUrl: "https://api.example.com",
  apiKey: "sk-the-key",
};

/** The same provider on the organisation's own hardware: the same kind, a base URL of its own, no key. */
const localForm: AiProviderForm = {
  name: "Our own box",
  kind: "openai-compatible",
  hosting: "local",
  baseUrl: "http://127.0.0.1:8000",
  apiKey: "",
};

function stored(overrides: Partial<AiProvider> = {}): AiProvider {
  return {
    id: "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b",
    name: "Speech",
    kind: "cartesia",
    hosting: "cloud",
    base_url: "https://api.example.com",
    endpoint_host: "api.example.com",
    has_api_key: true,
    voices: 1,
    models: 0,
    capabilities: [speaks()],
    created_at: "2026-09-27T09:00:00Z",
    updated_at: "2026-09-27T09:00:00Z",
    ...overrides,
  };
}

const storedModel: AiModel = {
  id: "9f1e2d3c-4b5a-4968-8776-5a4b3c2d1e0f",
  name: "Office recogniser",
  capability: "speech-to-text",
  provider_id: "local",
  provider_name: "Our own box",
  provider_kind: "openai-compatible",
  provider_hosting: "local",
  endpoint_host: "127.0.0.1",
  endpoint_url: "http://127.0.0.1:8000/v1/audio/transcriptions",
  sends: "the recorded audio of every call a Transcribe step runs on.",
  model: "a-recognition-model",
  language: "nl",
  created_at: "2026-09-27T09:00:00Z",
  updated_at: "2026-09-27T09:00:00Z",
};

const storedVoice: AiVoice = {
  id: "5d0e7a3c-8b1f-4c2e-9d6a-7f8e9a0b1c2d",
  name: "Receptionist",
  provider_id: stored().id,
  provider_name: "Speech",
  provider_kind: "cartesia",
  provider_hosting: "cloud",
  endpoint_host: "api.example.com",
  model: "sonic-3.6",
  voice: "db6b0ed5-d5d3-463d-ae85-518a07d3c2b4",
  created_at: "2026-09-27T09:00:00Z",
  updated_at: "2026-09-27T09:00:00Z",
};

describe("a provider's form", () => {
  it("offers the first kind's own base URL, so a hosted provider needs only a key", () => {
    const blank = blankProviderForm(KINDS);
    expect(blank.kind).toBe("cartesia");
    expect(blank.baseUrl).toBe("https://api.cartesia.ai");
    expect(blank.apiKey).toBe("");
    expect(blank.hosting).toBe("cloud");
  });

  it("never carries the stored key, so a change that touches nothing else keeps it", () => {
    const form = providerForm(stored());
    expect(form.apiKey).toBe("");
    expect(providerSettings(form).api_key).toBeNull();
    expect(providerProblems(form, stored())).toEqual([]);
  });

  it("sends a typed key trimmed, and an empty one as none", () => {
    expect(providerSettings({ ...hostedForm, apiKey: "  sk-the-key\n" }).api_key).toBe("sk-the-key");
    expect(providerSettings({ ...hostedForm, apiKey: "   " }).api_key).toBeNull();
    expect(providerSettings({ ...hostedForm, name: "  Speech  " }).name).toBe("Speech");
  });

  it("refuses a key over plain http to anything but loopback, and allows the same endpoint without one", () => {
    const exposed = { ...localForm, baseUrl: "http://speech.example.com", apiKey: "sk-the-key" };
    const problems = providerProblems(exposed, null);
    expect(problems.some((problem) => problem.includes("clear text"))).toBe(true);
    // The same endpoint with no key is fine, which is what shows the refusal is about the key.
    expect(providerProblems({ ...exposed, apiKey: "" }, null)).toEqual([]);
    // And so is a key over loopback, or over https.
    expect(providerProblems({ ...localForm, apiKey: "sk-the-key" }, null)).toEqual([]);
    expect(providerProblems(hostedForm, null)).toEqual([]);
  });

  it("refuses a key over plain http even when the key is only the stored one", () => {
    // Moving a provider that already has a key to a plain endpoint would start sending it in the clear.
    const moved = { ...providerForm(stored()), baseUrl: "http://speech.example.com", hosting: "local" as const };
    expect(providerProblems(moved, stored()).some((problem) => problem.includes("clear text"))).toBe(true);
    // With no stored key there is nothing to expose, so the same move is fine.
    expect(providerProblems(moved, stored({ has_api_key: false }))).toEqual([]);
  });

  it("needs https and a key for a provider on the internet", () => {
    const plain = { ...hostedForm, baseUrl: "http://speech.example.com", apiKey: "" };
    expect(providerProblems(plain, null).some((problem) => problem.includes("https://"))).toBe(true);
    expect(providerProblems({ ...hostedForm, apiKey: "" }, null)).toEqual(["A provider on the internet needs a key."]);
    // On your own hardware a key is optional, which is the whole point of the distinction.
    expect(providerProblems(localForm, null)).toEqual([]);
  });

  it("says what is missing before anything is sent", () => {
    expect(providerProblems({ ...hostedForm, name: "  " }, null)).toContain("Give the provider a name.");
    expect(providerProblems({ ...hostedForm, baseUrl: "api.example.com" }, null)).toEqual([
      "Give the endpoint address: an https:// address, or http:// for one on this machine.",
    ]);
    expect(providerProblems({ ...hostedForm, apiKey: "sk the key" }, null)).toContain(
      "The key has a space in it. Check what was pasted.",
    );
  });
});

describe("what an administrator is told when they choose where a provider runs", () => {
  it("offers a service on the internet and your own hardware as equal choices", () => {
    expect(HOSTINGS.map((candidate) => candidate.value)).toEqual(["cloud", "local"]);
    const cloud = HOSTINGS.find((candidate) => candidate.value === "cloud");
    const local = HOSTINGS.find((candidate) => candidate.value === "local");
    // Each says what it means for the organisation's data, which is the point of the distinction.
    expect(cloud?.hint).toContain("prompt text you write is sent to them");
    expect(cloud?.hint).toContain("Nothing else is");
    expect(local?.hint).toContain("Nothing leaves your network");
    expect(local?.label).toBe("Your own hardware");
    expect(hostingLabel("local")).toBe("Your own hardware");
  });

  it("names each interface, including the one a self-hosted endpoint uses", () => {
    expect(PROVIDER_KINDS.map((candidate) => candidate.value)).toEqual([
      "cartesia",
      "deepgram",
      "openai-compatible",
      "anthropic",
    ]);
    // The kind is the interface, not the company: a self-hosted endpoint serving the same route uses it.
    expect(kindLabel("openai-compatible")).toBe("OpenAI-compatible");
    expect(kindLabel("cartesia")).toBe("Cartesia");
  });
});

describe("an endpoint address", () => {
  it("is an absolute http or https URL with a host and nothing after the path", () => {
    expect(endpointOf("https://api.example.com")).toEqual({ secure: true, host: "api.example.com" });
    expect(endpointOf("  http://127.0.0.1:8000/v1  ")).toEqual({ secure: false, host: "127.0.0.1" });
    expect(endpointOf("http://[::1]:8000/v1")).toEqual({ secure: false, host: "[::1]" });
    expect(endpointOf("https://gateway.example.com/speech")).toEqual({ secure: true, host: "gateway.example.com" });
    for (const refused of [
      "",
      "api.example.com",
      "ftp://api.example.com",
      "https://",
      "https://api.example.com/v1?key=abc",
      "https://api.example.com/v1#part",
      "https://user:secret@api.example.com",
      "https://api example.com",
    ]) {
      expect(endpointOf(refused), refused).toBeNull();
    }
  });

  it("carries a key over TLS or to a loopback address and nowhere else", () => {
    expect(mayCarryAKey("https://api.example.com")).toBe(true);
    expect(mayCarryAKey("http://127.0.0.1:8000")).toBe(true);
    expect(mayCarryAKey("http://[::1]:8000")).toBe(true);
    expect(mayCarryAKey("http://speech.example.com")).toBe(false);
    expect(mayCarryAKey("http://192.0.2.7:8000")).toBe(false);
    // A name that usually resolves to loopback is still a name, as the server also holds.
    expect(mayCarryAKey("http://localhost:8000")).toBe(false);
    expect(mayCarryAKey("not a url")).toBe(false);
  });

  it("recognises a loopback address written out and never a name", () => {
    expect(isLoopbackHost("127.0.0.1")).toBe(true);
    expect(isLoopbackHost("127.3.2.1")).toBe(true);
    expect(isLoopbackHost("[::1]")).toBe(true);
    expect(isLoopbackHost("localhost")).toBe(false);
    expect(isLoopbackHost("192.0.2.7")).toBe(false);
    expect(isLoopbackHost("127.0.0.999")).toBe(false);
    expect(isLoopbackHost("")).toBe(false);
  });

  it("shows the whole URL a generation will use, so nobody has to guess at it", () => {
    expect(speechUrl(hostedForm, KINDS)).toBe("https://api.example.com/tts/bytes");
    expect(speechUrl(localForm, KINDS)).toBe("http://127.0.0.1:8000/v1/audio/speech");
    // A base URL with a trailing slash joins to one slash, not two.
    expect(speechUrl({ ...localForm, baseUrl: "http://127.0.0.1:8000/" }, KINDS)).toBe(
      "http://127.0.0.1:8000/v1/audio/speech",
    );
    expect(speechUrl({ ...hostedForm, baseUrl: "not a url" }, KINDS)).toBeNull();
  });
});

describe("a voice's form", () => {
  const providers = [stored(), stored({ id: "other", kind: "deepgram", name: "Other" })];

  it("takes a voice identifier only for a kind whose model does not name the voice", () => {
    const onCartesia: AiVoiceForm = { name: "Receptionist", providerId: stored().id, model: "sonic-3.6", voice: "a-voice" };
    expect(needsAVoiceIdentifier(onCartesia, providers, KINDS)).toBe(true);
    expect(voiceSettings(onCartesia, providers, KINDS).voice).toBe("a-voice");
    expect(voiceProblems(onCartesia, providers, KINDS)).toEqual([]);
    expect(voiceProblems({ ...onCartesia, voice: "" }, providers, KINDS)).toContain(
      "This provider needs a voice identifier beside the model.",
    );

    // Moved to the kind whose model is the voice, what was typed is not sent and is not demanded.
    const onDeepgram: AiVoiceForm = { ...onCartesia, providerId: "other", model: "aura-2-thalia-en" };
    expect(needsAVoiceIdentifier(onDeepgram, providers, KINDS)).toBe(false);
    expect(voiceSettings(onDeepgram, providers, KINDS).voice).toBeNull();
    expect(voiceProblems(onDeepgram, providers, KINDS)).toEqual([]);
  });

  it("reads a stored voice back with the identifier it has, or none", () => {
    expect(voiceForm(storedVoice).voice).toBe("db6b0ed5-d5d3-463d-ae85-518a07d3c2b4");
    expect(voiceForm({ ...storedVoice, voice: null }).voice).toBe("");
    expect(blankVoiceForm(providers).providerId).toBe(stored().id);
    expect(blankVoiceForm([]).providerId).toBe("");
  });

  it("says what is missing before anything is sent", () => {
    const blank = blankVoiceForm(providers);
    expect(voiceProblems(blank, providers, KINDS)).toEqual([
      "Give the voice a name.",
      "Give the provider's model identifier.",
      "This provider needs a voice identifier beside the model.",
    ]);
    expect(voiceProblems({ ...blank, providerId: "" }, providers, KINDS)).toContain("Choose the provider it is on.");
  });

  it("trims what it sends", () => {
    const typed: AiVoiceForm = { name: "  Receptionist  ", providerId: stored().id, model: "  sonic-3.6 ", voice: " a-voice " };
    expect(voiceSettings(typed, providers, KINDS)).toEqual({
      name: "Receptionist",
      provider_id: stored().id,
      model: "sonic-3.6",
      voice: "a-voice",
    });
  });
});

describe("the text a prompt is spoken from", () => {
  it("needs a name, a voice and something to say", () => {
    expect(textProblems("Thank you for calling.", storedVoice.id, "Greeting")).toEqual([]);
    expect(textProblems("Hello.", storedVoice.id, " ")).toContain("Give the prompt a name.");
    expect(textProblems("Hello.", "", "Greeting")).toContain("Choose a voice.");
    expect(textProblems("   ", storedVoice.id, "Greeting")).toContain("Write what the prompt should say.");
  });

  it("is bounded at the same length the server accepts", () => {
    expect(textProblems("a".repeat(MAX_PROMPT_TEXT_CHARS), storedVoice.id, "Greeting")).toEqual([]);
    expect(textProblems("a".repeat(MAX_PROMPT_TEXT_CHARS + 1), storedVoice.id, "Greeting")).toEqual([
      `A prompt may be at most ${MAX_PROMPT_TEXT_CHARS} characters of text.`,
    ]);
  });
});

describe("what a provider can be set up for", () => {
  it("is read from the server, so the browser holds no second claim about what is sent", () => {
    expect(capabilitiesOf("cartesia", KINDS).map((candidate) => candidate.capability)).toEqual(["text-to-speech"]);
    expect(capabilitiesOf("deepgram", KINDS).map((candidate) => candidate.capability)).toEqual([
      "text-to-speech",
      "speech-to-text",
    ]);
    expect(capabilitiesOf("anthropic", KINDS).map((candidate) => candidate.capability)).toEqual([
      "language-model",
      "flow-copilot",
    ]);
    // A kind the catalogue has not sent yet serves nothing, rather than everything.
    expect(capabilitiesOf("deepgram", [])).toEqual([]);
    expect(kindServes("deepgram", "speech-to-text", KINDS)).toBe(true);
    expect(kindServes("cartesia", "speech-to-text", KINDS)).toBe(false);
    expect(kindServes("anthropic", "text-to-speech", KINDS)).toBe(false);
  });

  it("speaking and drafting send what was typed here, and the other two send what came off a call", () => {
    const sending = KINDS.flatMap((kind) => kind.capabilities);
    for (const capability of sending) {
      expect(capability.sends_call_content, capability.capability).toBe(
        capability.capability === "speech-to-text" || capability.capability === "language-model",
      );
    }
  });

  /** The copilot refuses any model that is not set up for drafting, so a console that cannot set one up
   *  leaves the copilot saying "no model" beside a provider that serves it. That is how this was found. */
  it("lets a model be set up for drafting call flows, under a name of its own", () => {
    expect(MODEL_CAPABILITIES).toContain("flow-copilot");
    expect(capabilityLabel("flow-copilot")).toBe("Drafting call flows");
    // Not the language model's label: the two send different things and are agreed to separately.
    expect(capabilityLabel("flow-copilot")).not.toBe(capabilityLabel("language-model"));
    const drafting = blankModelForm(
      [stored({ id: "speaks" }), stored({ id: "reasoning", kind: "anthropic" })],
      KINDS,
      "flow-copilot",
    );
    expect(drafting.providerId).toBe("reasoning");
    expect(modelProblems({ ...drafting, name: "Drafter", model: "a-model" }, [stored({ id: "reasoning", kind: "anthropic" })], KINDS)).toEqual([]);
    expect(modelSettings({ ...drafting, name: "Drafter", model: "a-model" }).capability).toBe("flow-copilot");
  });

  it("says when each capability is used, and never ties drafting to a call", () => {
    expect(usedWhen("speech-to-text")).toContain("Transcribe step");
    expect(usedWhen("language-model")).toContain("Transcribe step");
    expect(usedWhen("flow-copilot")).toContain("copilot");
    expect(usedWhen("flow-copilot")).not.toContain("Transcribe");
    expect(usedWhen("flow-copilot")).not.toContain("call whose");
  });

  it("reads whether a model sends call content off the server's description, not off its own guess", () => {
    const drafter: AiModel = { ...storedModel, capability: "flow-copilot", provider_kind: "anthropic" };
    expect(modelSendsCallContent(drafter, KINDS)).toBe(false);
    expect(modelSendsCallContent(storedModel, KINDS)).toBe(true);
    expect(modelSendsCallContent({ ...storedModel, capability: "language-model" }, KINDS)).toBe(true);
    // Before the catalogue has loaded nothing is known, and the stronger notice is the safe answer.
    expect(modelSendsCallContent(drafter, [])).toBe(true);
  });

  it("names each capability, and says what a model set up for it is for", () => {
    expect(CAPABILITIES.map((candidate) => candidate.value)).toEqual([
      "text-to-speech",
      "speech-to-text",
      "language-model",
      "flow-copilot",
    ]);
    expect(capabilityLabel("speech-to-text")).toBe("Recognising speech");
    expect(capabilityLabel("language-model")).toBe("A language model");
    // Every one of them says it depends on a step in a flow, or on writing a prompt — never that it is on
    // for the organisation.
    for (const capability of CAPABILITIES) {
      expect(capability.what.length, capability.value).toBeGreaterThan(20);
    }
    const recognising = CAPABILITIES.find((candidate) => candidate.value === "speech-to-text");
    expect(recognising?.what).toContain("Transcribe step");
    // Speaking is not something a model is set up for: a voice covers it.
    expect(MODEL_CAPABILITIES).toEqual(["speech-to-text", "language-model", "flow-copilot"]);
  });

  it("shows the whole URL each capability goes to, which is not the same path for each", () => {
    expect(capabilityUrl("https://api.deepgram.com", "deepgram", "speech-to-text", KINDS)).toBe(
      "https://api.deepgram.com/v1/listen",
    );
    expect(capabilityUrl("https://api.deepgram.com", "deepgram", "text-to-speech", KINDS)).toBe(
      "https://api.deepgram.com/v1/speak",
    );
    // The self-hosted case, which is the whole point of configuring by base URL.
    expect(capabilityUrl("http://127.0.0.1:8000/", "openai-compatible", "speech-to-text", KINDS)).toBe(
      "http://127.0.0.1:8000/v1/audio/transcriptions",
    );
    // A capability the kind does not serve has no URL, rather than one that would 404.
    expect(capabilityUrl("https://api.cartesia.ai", "cartesia", "language-model", KINDS)).toBeNull();
    expect(capabilityUrl("not a url", "deepgram", "speech-to-text", KINDS)).toBeNull();
  });
});

describe("a recogniser or language model's form", () => {
  const providers = [
    stored({ id: "local", name: "Our own box", kind: "openai-compatible", hosting: "local", capabilities: capabilitiesOf("openai-compatible", KINDS) }),
    stored({ id: "reasoning", name: "Reasoning", kind: "anthropic", capabilities: capabilitiesOf("anthropic", KINDS) }),
    stored({ id: "speaks", name: "Speech only", kind: "cartesia", capabilities: capabilitiesOf("cartesia", KINDS) }),
  ];

  it("opens on a provider that can actually serve what is being set up", () => {
    const recogniser = blankModelForm(providers, KINDS, "speech-to-text");
    expect(recogniser.capability).toBe("speech-to-text");
    // Not "speaks", which is first in the list but cannot recognise anything.
    expect(recogniser.providerId).toBe("local");
    const summariser = blankModelForm(providers, KINDS, "language-model");
    expect(summariser.providerId).toBe("local");
    // With only a speech provider there is nothing that can serve it, and the form says so through its
    // problems rather than by silently offering one.
    const onlySpeech = blankModelForm([providers[2]!], KINDS, "speech-to-text");
    expect(modelProblems(onlySpeech, [providers[2]!], KINDS).some((problem) => problem.includes("does not do"))).toBe(
      true,
    );
    expect(blankModelForm([], KINDS).providerId).toBe("");
  });

  it("refuses a provider that does not serve the capability, and names what it does serve", () => {
    const form: AiModelForm = {
      name: "Wrong way round",
      capability: "speech-to-text",
      providerId: "reasoning",
      model: "a-model",
      language: "",
    };
    const problems = modelProblems(form, providers, KINDS);
    expect(problems.some((problem) => problem.includes("does not do recognising speech"))).toBe(true);
    expect(problems.some((problem) => problem.includes("a language model"))).toBe(true);
    // The same provider for what it does serve is accepted, so the refusal is about the pairing and not
    // about the provider.
    expect(modelProblems({ ...form, capability: "language-model" }, providers, KINDS)).toEqual([]);
  });

  it("takes a language for a recogniser and not for a language model", () => {
    expect(takesALanguage("speech-to-text")).toBe(true);
    expect(takesALanguage("language-model")).toBe(false);
    const recogniser: AiModelForm = {
      name: "Office recogniser",
      capability: "speech-to-text",
      providerId: "local",
      model: "a-recognition-model",
      language: "  nl  ",
    };
    expect(modelSettings(recogniser).language).toBe("nl");
    expect(modelProblems(recogniser, providers, KINDS)).toEqual([]);
    // Empty means let the provider decide, which every one of them can.
    expect(modelSettings({ ...recogniser, language: "  " }).language).toBeNull();
    // On a language model a language is dropped rather than sent, and the form says why.
    const summariser: AiModelForm = { ...recogniser, capability: "language-model", language: "nl" };
    expect(modelSettings(summariser).language).toBeNull();
    expect(modelProblems(summariser, providers, KINDS).some((problem) => problem.includes("already in"))).toBe(true);
    // And a tag that is not one is refused before anything is sent.
    expect(modelProblems({ ...recogniser, language: "Dutch please" }, providers, KINDS)).toContain(
      "A language is a tag such as nl or en-GB.",
    );
  });

  it("reads a stored one back, and trims what it sends", () => {
    const form = modelForm(storedModel);
    expect(form).toEqual({
      name: "Office recogniser",
      capability: "speech-to-text",
      providerId: "local",
      model: "a-recognition-model",
      language: "nl",
    });
    expect(modelForm({ ...storedModel, language: null }).language).toBe("");
    expect(modelSettings({ ...form, name: "  Office recogniser  ", model: "  a-recognition-model " })).toEqual({
      name: "Office recogniser",
      capability: "speech-to-text",
      provider_id: "local",
      model: "a-recognition-model",
      language: "nl",
    });
  });

  it("says what is missing before anything is sent", () => {
    const blank = blankModelForm(providers, KINDS);
    expect(modelProblems(blank, providers, KINDS)).toEqual([
      "Give it a name.",
      "Give the provider's model identifier.",
    ]);
    expect(modelProblems({ ...blank, providerId: "" }, providers, KINDS)).toContain("Choose the provider it is on.");
  });
});
