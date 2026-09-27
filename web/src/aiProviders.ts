// An AI provider and a voice as their forms are typed, and the settings the API takes from that. The
// server checks every setting again and has the last word (`ai::providers`); these checks say what is
// missing, and what would be unsafe to send, before anything is sent.

import type {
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
];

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

/** The whole URL a generation will use, so an administrator sees where the text goes rather than
 *  guessing at it; null while the base URL is not one yet. */
export function speechUrl(form: AiProviderForm, kinds: AiProviderKindDescription[]): string | null {
  const endpoint = endpointOf(form.baseUrl);
  if (!endpoint) return null;
  const path = kinds.find((candidate) => candidate.kind === form.kind)?.speech_path;
  return path ? `${form.baseUrl.trim().replace(/\/+$/, "")}${path}` : null;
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
