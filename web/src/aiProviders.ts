// An AI provider and a voice as their forms are typed, and the settings the API takes from that. The
// server checks every setting again and has the last word (`ai::providers`); these checks say what is
// missing, and what would be unsafe to send, before anything is sent.

import type {
  AiCapability,
  AiCapabilityDescription,
  AiModel,
  AiModelSettings,
  AiProvider,
  AiProviderHosting,
  AiProviderKind,
  AiProviderKindDescription,
  AiProviderSettings,
  AiVoice,
  AiVoiceSettings,
} from "./api/types";

/** The most text one prompt may be spoken from. Matches `speech::MAX_TEXT_CHARS`. */
export const MAX_PROMPT_TEXT_CHARS = 2000;

/** What each kind is called where an administrator picks one. The kind is the interface an endpoint
 *  speaks, which is why a self-hosted endpoint uses the same one as the service that defined it. */
export const PROVIDER_KINDS: { value: AiProviderKind; label: string }[] = [
  { value: "cartesia", label: "Cartesia" },
  { value: "deepgram", label: "Deepgram" },
  { value: "openai-compatible", label: "OpenAI-compatible" },
  { value: "anthropic", label: "Anthropic" },
];

/** What each capability is called, and what a model set up for it is *for*. The sentence about what
 *  leaves the machine is NOT here: it comes from the server (`AiCapabilityDescription.sends`), so the
 *  claim an administrator reads cannot drift from the code that builds the request. */
export const CAPABILITIES: { value: AiCapability; label: string; what: string }[] = [
  {
    value: "text-to-speech",
    label: "Speaking text",
    what: "Writing a prompt instead of recording one.",
  },
  {
    value: "speech-to-text",
    label: "Recognising speech",
    what: "Transcribing a call, where a flow has a Transcribe step in it.",
  },
  {
    value: "language-model",
    label: "A language model",
    what: "Summarising a call's transcript, where the Transcribe step asks for a summary.",
  },
  {
    value: "flow-copilot",
    label: "Drafting call flows",
    what: "Drafting a flow from a description, in the flow editor's Copilot tab.",
  },
];

export function capabilityLabel(capability: AiCapability): string {
  return CAPABILITIES.find((candidate) => candidate.value === capability)?.label ?? capability;
}

/** The capabilities a model can be set up for. Speaking is not one: a voice carries a voice identifier
 *  beside its model and lives in the prompt editor, so it has a list of its own.
 *
 *  Drafting is one, and is not the language model under another name: the copilot takes only a model set
 *  up for drafting, because what it sends is the organisation's directory and not a transcript, and the
 *  two are agreed to separately. */
export const MODEL_CAPABILITIES: AiCapability[] = ["speech-to-text", "language-model", "flow-copilot"];

/** When a model set up for `capability` is used at all, to print after what it sends. A recogniser and
 *  a language model are reached only by a call; the copilot's model is reached by no call. */
export function usedWhen(capability: AiCapability): string {
  if (capability === "flow-copilot") {
    return "It happens only when someone asks the copilot to draft a flow, and no call uses it.";
  }
  if (capability === "text-to-speech") return "It happens only when a prompt is written.";
  return "It happens only on a call whose flow has a Transcribe step in it.";
}

/** Whether using `model` sends something that came off a call, as the server describes its capability.
 *  True while the catalogue has not answered: the stronger notice is the one to show when unsure. */
export function modelSendsCallContent(model: AiModel, kinds: AiProviderKindDescription[]): boolean {
  return (
    capabilitiesOf(model.provider_kind, kinds).find((candidate) => candidate.capability === model.capability)
      ?.sends_call_content ?? true
  );
}

export const HOSTINGS: { value: AiProviderHosting; label: string; hint: string }[] = [
  {
    value: "cloud",
    label: "A service on the internet",
    hint: "The prompt text you write is sent to them over HTTPS. Nothing else is.",
  },
  {
    value: "local",
    label: "Your own hardware",
    hint: "An endpoint you run. Nothing leaves your network, so a plain http:// address is allowed for it.",
  },
];

export function kindLabel(kind: AiProviderKind): string {
  return PROVIDER_KINDS.find((candidate) => candidate.value === kind)?.label ?? kind;
}

export function hostingLabel(hosting: AiProviderHosting): string {
  return hosting === "local" ? "Your own hardware" : "A service on the internet";
}

/** A provider's form as typed. */
export interface AiProviderForm {
  name: string;
  kind: AiProviderKind;
  hosting: AiProviderHosting;
  baseUrl: string;
  apiKey: string;
}

export function blankProviderForm(kinds: AiProviderKindDescription[]): AiProviderForm {
  const first = kinds[0];
  return {
    name: "",
    kind: first?.kind ?? "openai-compatible",
    hosting: "cloud",
    baseUrl: first?.default_base_url ?? "",
    apiKey: "",
  };
}

/** A stored provider's form, to change it: no key, since the stored one is never shown. */
export function providerForm(provider: AiProvider): AiProviderForm {
  return {
    name: provider.name,
    kind: provider.kind,
    hosting: provider.hosting,
    baseUrl: provider.base_url,
    apiKey: "",
  };
}

/** The settings a form sends. */
export function providerSettings(form: AiProviderForm): AiProviderSettings {
  return {
    name: form.name.trim(),
    kind: form.kind,
    hosting: form.hosting,
    base_url: form.baseUrl.trim(),
    // Empty is none, which keeps the stored key on a change. Trimmed: a key copied out of a dashboard
    // arrives with a line ending, and no key format has whitespace in it.
    api_key: form.apiKey.trim() === "" ? null : form.apiKey.trim(),
  };
}

/** Whether `host` is a loopback address written out. A name is not one, however it usually resolves,
 *  which is the same rule the server applies. */
export function isLoopbackHost(host: string): boolean {
  const bare = host.replace(/^\[/, "").replace(/\]$/, "");
  if (bare === "::1") return true;
  const octets = bare.split(".");
  if (octets.length !== 4) return false;
  if (!octets.every((octet) => /^\d{1,3}$/.test(octet) && Number(octet) <= 255)) return false;
  return octets[0] === "127";
}

/** The scheme and host of a base URL as typed, or null when it is not one yet. The same shape the
 *  server accepts: an absolute http or https URL, no query, no fragment, no credentials. */
export function endpointOf(baseUrl: string): { secure: boolean; host: string } | null {
  const trimmed = baseUrl.trim();
  const match = /^(https?):\/\/([^/?#@\s]+)(\/[^?#\s]*)?$/.exec(trimmed);
  if (!match) return null;
  const [, scheme, authority] = match;
  if (!scheme || !authority) return null;
  const bracketed = /^\[([^\]]+)\]/.exec(authority);
  const host = bracketed ? `[${bracketed[1]}]` : (authority.split(":")[0] ?? "");
  if (!host) return null;
  return { secure: scheme === "https", host };
}

/** Whether a key may be sent to this endpoint at all: over TLS, or to a loopback address. */
export function mayCarryAKey(baseUrl: string): boolean {
  const endpoint = endpointOf(baseUrl);
  if (!endpoint) return false;
  return endpoint.secure || isLoopbackHost(endpoint.host);
}

/** What a kind serves, as the server describes it. Empty while the catalogue has not loaded. */
export function capabilitiesOf(
  kind: AiProviderKind,
  kinds: AiProviderKindDescription[],
): AiCapabilityDescription[] {
  return kinds.find((candidate) => candidate.kind === kind)?.capabilities ?? [];
}

/** Whether a kind serves `capability` at all. */
export function kindServes(
  kind: AiProviderKind,
  capability: AiCapability,
  kinds: AiProviderKindDescription[],
): boolean {
  return capabilitiesOf(kind, kinds).some((candidate) => candidate.capability === capability);
}

/** The whole URL a call for `capability` will use, so an administrator sees where what they are agreeing
 *  to actually goes rather than guessing at it; null while the base URL is not one yet, or where this kind
 *  does not serve that capability. */
export function capabilityUrl(
  baseUrl: string,
  kind: AiProviderKind,
  capability: AiCapability,
  kinds: AiProviderKindDescription[],
): string | null {
  const endpoint = endpointOf(baseUrl);
  if (!endpoint) return null;
  const path = capabilitiesOf(kind, kinds).find((candidate) => candidate.capability === capability)?.path;
  return path ? `${baseUrl.trim().replace(/\/+$/, "")}${path}` : null;
}

/** The whole URL a generation will use. Kept for the provider form, which shows where speech goes. */
export function speechUrl(form: AiProviderForm, kinds: AiProviderKindDescription[]): string | null {
  return capabilityUrl(form.baseUrl, form.kind, "text-to-speech", kinds);
}

/** Why a provider form cannot be sent yet, in the order to fix them; empty when it can. `stored` is the
 *  provider being changed, whose key a change without one keeps. */
export function providerProblems(form: AiProviderForm, stored: AiProvider | null): string[] {
  const problems: string[] = [];
  if (!form.name.trim()) problems.push("Give the provider a name.");
  const endpoint = endpointOf(form.baseUrl);
  if (!endpoint) {
    problems.push("Give the endpoint address: an https:// address, or http:// for one on this machine.");
    return problems;
  }
  const typedKey = form.apiKey.trim() !== "";
  const willHaveKey = typedKey || (stored?.has_api_key ?? false);
  if (!endpoint.secure && !isLoopbackHost(endpoint.host) && willHaveKey) {
    problems.push(
      `A key cannot be sent to ${endpoint.host} over plain http, where it would travel in clear text. Serve the endpoint over https, or reach it over loopback.`,
    );
  }
  if (!endpoint.secure && form.hosting === "cloud") {
    problems.push("A provider reached over the internet must have an https:// address.");
  }
  if (form.hosting === "cloud" && !willHaveKey) {
    problems.push("A provider on the internet needs a key.");
  }
  if (typedKey && /\s/.test(form.apiKey.trim())) {
    problems.push("The key has a space in it. Check what was pasted.");
  }
  return problems;
}

/** A voice's form as typed. */
export interface AiVoiceForm {
  name: string;
  providerId: string;
  model: string;
  voice: string;
}

export function blankVoiceForm(providers: AiProvider[]): AiVoiceForm {
  return { name: "", providerId: providers[0]?.id ?? "", model: "", voice: "" };
}

export function voiceForm(voice: AiVoice): AiVoiceForm {
  return {
    name: voice.name,
    providerId: voice.provider_id,
    model: voice.model,
    voice: voice.voice ?? "",
  };
}

/** Whether the kind of the form's provider names the voice by an identifier beside the model. One
 *  provider's models each are a voice, so a field for one would go nowhere. */
export function needsAVoiceIdentifier(
  form: AiVoiceForm,
  providers: AiProvider[],
  kinds: AiProviderKindDescription[],
): boolean {
  const kind = providers.find((provider) => provider.id === form.providerId)?.kind;
  return kinds.find((candidate) => candidate.kind === kind)?.needs_a_voice_identifier ?? false;
}

export function voiceSettings(
  form: AiVoiceForm,
  providers: AiProvider[],
  kinds: AiProviderKindDescription[],
): AiVoiceSettings {
  const needsIdentifier = needsAVoiceIdentifier(form, providers, kinds);
  return {
    name: form.name.trim(),
    provider_id: form.providerId,
    model: form.model.trim(),
    // Not sent for a kind whose model names the voice, whatever was typed before switching provider.
    voice: needsIdentifier && form.voice.trim() !== "" ? form.voice.trim() : null,
  };
}

export function voiceProblems(
  form: AiVoiceForm,
  providers: AiProvider[],
  kinds: AiProviderKindDescription[],
): string[] {
  const problems: string[] = [];
  if (!form.name.trim()) problems.push("Give the voice a name.");
  if (!form.providerId) problems.push("Choose the provider it is on.");
  if (!form.model.trim()) problems.push("Give the provider's model identifier.");
  if (needsAVoiceIdentifier(form, providers, kinds) && !form.voice.trim()) {
    problems.push("This provider needs a voice identifier beside the model.");
  }
  return problems;
}

/** A model's form as typed. */
export interface AiModelForm {
  name: string;
  capability: AiCapability;
  providerId: string;
  model: string;
  language: string;
}

/** A blank form, opened on the first provider that can serve `capability` where there is one. Opening it
 *  on a provider that cannot serve what is asked for would show a refusal before anything was typed. */
export function blankModelForm(
  providers: AiProvider[],
  kinds: AiProviderKindDescription[],
  capability: AiCapability = "speech-to-text",
): AiModelForm {
  const able = providers.filter((provider) => kindServes(provider.kind, capability, kinds));
  return {
    name: "",
    capability,
    providerId: able[0]?.id ?? providers[0]?.id ?? "",
    model: "",
    language: "",
  };
}

export function modelForm(model: AiModel): AiModelForm {
  return {
    name: model.name,
    capability: model.capability,
    providerId: model.provider_id,
    model: model.model,
    language: model.language ?? "",
  };
}

/** Whether a model set up for this capability takes a language, which only a recogniser does. */
export function takesALanguage(capability: AiCapability): boolean {
  return capability === "speech-to-text";
}

export function modelSettings(form: AiModelForm): AiModelSettings {
  return {
    name: form.name.trim(),
    capability: form.capability,
    provider_id: form.providerId,
    model: form.model.trim(),
    language: takesALanguage(form.capability) && form.language.trim() !== "" ? form.language.trim() : null,
  };
}

/** Why a model form cannot be sent yet, in the order to fix them; empty when it can. The same rules the
 *  server holds, so a refusal is rare rather than the normal way to find out. */
export function modelProblems(
  form: AiModelForm,
  providers: AiProvider[],
  kinds: AiProviderKindDescription[],
): string[] {
  const problems: string[] = [];
  if (!form.name.trim()) problems.push("Give it a name.");
  if (!form.providerId) problems.push("Choose the provider it is on.");
  const provider = providers.find((candidate) => candidate.id === form.providerId);
  if (provider && !kindServes(provider.kind, form.capability, kinds)) {
    const serves = capabilitiesOf(provider.kind, kinds)
      .map((candidate) => capabilityLabel(candidate.capability).toLowerCase())
      .join(" and ");
    problems.push(
      `“${provider.name}” does not do ${capabilityLabel(form.capability).toLowerCase()}; it does ${serves}.`,
    );
  }
  if (!form.model.trim()) problems.push("Give the provider's model identifier.");
  if (form.language.trim() !== "" && !takesALanguage(form.capability)) {
    problems.push(
      form.capability === "flow-copilot"
        ? "A model that drafts flows takes no language."
        : "A language model takes the transcript in whatever language it is already in.",
    );
  }
  if (form.language.trim() !== "" && !/^[A-Za-z0-9-]+$/.test(form.language.trim())) {
    problems.push("A language is a tag such as nl or en-GB.");
  }
  return problems;
}

/** Why a prompt cannot be spoken from this text yet; empty when it can. */
export function textProblems(text: string, voiceId: string, name: string): string[] {
  const problems: string[] = [];
  if (!name.trim()) problems.push("Give the prompt a name.");
  if (!voiceId) problems.push("Choose a voice.");
  const trimmed = text.trim();
  if (!trimmed) problems.push("Write what the prompt should say.");
  else if (trimmed.length > MAX_PROMPT_TEXT_CHARS) {
    problems.push(`A prompt may be at most ${MAX_PROMPT_TEXT_CHARS} characters of text.`);
  }
  return problems;
}
