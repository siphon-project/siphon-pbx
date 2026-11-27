// The organisation's transcriber, as a form: the pure half, so it can be tested without rendering
// anything.
//
// **What a transcriber is, and why it has no name.** A flow's Transcribe step names nothing: which
// recogniser does the work is the organisation's own setting rather than the flow's, so a published flow
// version holds no id to go stale when it is changed. That is the opposite of a voice bot, which is named
// because what a flow chooses there is *which bot takes the call*. So this page configures one thing, not
// a list.
//
// **Two kinds, and neither is the real one.** One somebody else runs is reached at an address and proves
// itself with a secret, which is what every transcriber was. One this deployment runs has no address of
// its own — the media engine dials the deployment's own voice runtime — and holds no secret, because it
// authenticates as that runtime. What an administrator chooses for it is which of the organisation's
// recognisers hears the call.
//
// **The disclosure comes from the server and this module does not write one.** What a transcribed call
// sends is a property of the code that sends it, so the sentences travel with the record
// (`TranscriberSettingsRead.kinds[].sends`) and the page prints them as they stand. A sentence written
// here would be a second copy, free to drift — and the two kinds send a call's audio to materially
// different places, so a wording that covered both would be the kind that is technically true and
// misleading: one takes it off this machine, and the other takes it to a runtime on this machine which
// then sends it on to whatever recogniser was named, **which may itself be off the machine**.
//
// The one rule restated in the browser rather than only on the server: a caller's voice may cross a
// network in the clear only to a loopback address written out. The server refuses anything else in Rust
// and again in a database constraint, so this is the third copy — and it is here so an administrator is
// told while they are typing rather than after they submit.

import type {
  AiCapability,
  AiModel,
  Transcriber,
  TranscriberKind,
  TranscriberRoleDescription,
  TranscriberRoleName,
  TranscriberSettings,
} from "./api/types";

/** The form. `secret` is write-only: blank leaves the stored one alone. */
export interface TranscriberForm {
  kind: TranscriberKind;
  endpoint: string;
  secret: string;
  /** The id of one of the organisation's recognisers, or empty when the runtime loads one itself. */
  speechToText: string;
  /** The identifier of a recogniser the runtime loads itself, or empty when one is configured. */
  localSpeechToText: string;
  /** The id of the language model that writes a summary, or empty for no summaries. */
  languageModel: string;
}

/** The shortest secret the server will take. Restated so the browser can say so first. */
export const MIN_SECRET_LENGTH = 16;

/** The longest endpoint the server will take, matching the column. */
export const MAX_ENDPOINT_LENGTH = 512;

/** The longest identifier of a model the runtime loads itself, matching the column. */
export const MAX_LOCAL_MODEL_LENGTH = 128;

/** The form before anything is stored.
 *
 * It starts on the kind this deployment runs wherever the deployment can run one, because that is the
 * kind that keeps a call's audio on this machine: sending it elsewhere should be chosen, not left as it
 * was found. Where nothing here runs one it starts on the only kind that can be saved. */
export function blankTranscriberForm(runsTranscription = false): TranscriberForm {
  return {
    kind: runsTranscription ? "hosted" : "endpoint",
    endpoint: "",
    secret: "",
    speechToText: "",
    localSpeechToText: "",
    languageModel: "",
  };
}

/** The form for a transcriber already stored. Never its secret: there is no way to read one back. */
export function formFor(stored: Transcriber): TranscriberForm {
  const recogniser = stored.roles.find((role) => role.role === "speech_to_text");
  const summariser = stored.roles.find((role) => role.role === "language_model");
  return {
    kind: stored.kind,
    endpoint: stored.endpoint ?? "",
    secret: "",
    // A configured role carries the model's own id, which is what pre-selects the picker; a local one
    // carries the identifier it is loaded with and no id, because it is a row in no table. Filling the
    // wrong half would be an edit that silently cleared a job nobody touched.
    speechToText: recogniser && !recogniser.is_local ? (recogniser.id ?? "") : "",
    localSpeechToText: recogniser?.is_local ? recogniser.name : "",
    languageModel: summariser?.id ?? "",
  };
}

/** Whether `host` is a loopback address written out. A name is not one, however it usually resolves —
 *  which is the whole point: `localhost` can be made to resolve anywhere. */
export function isLoopback(host: string): boolean {
  const bare = host.replace(/^\[/, "").replace(/\]$/, "");
  if (bare === "::1") return true;
  const octets = bare.split(".");
  if (octets.length !== 4) return false;
  return (
    octets.every((octet) => /^\d{1,3}$/.test(octet) && Number(octet) <= 255) && octets[0] === "127"
  );
}

/** The address as the server parses it: scheme, authority and path, with the host on its own. `null`
 *  where it is not an address at all. */
export function parseEndpoint(endpoint: string): { secure: boolean; host: string } | null {
  const trimmed = endpoint.trim();
  const match = /^(wss?):\/\/([^/?#]+)([^?#]*)$/.exec(trimmed);
  if (!match) return null;
  const scheme = match[1] ?? "";
  const authority = match[2] ?? "";
  const path = match[3] ?? "";
  if (authority.includes("@") || /\s/.test(trimmed)) return null;
  if (path.endsWith("/") && path.length > 1) return null;
  const host = authority.startsWith("[")
    ? (authority.match(/^\[[^\]]*\]/)?.[0] ?? "")
    : (authority.split(":")[0] ?? "");
  if (!host || host === "[]") return null;
  return { secure: scheme === "wss", host };
}

/** Which capability of an AI provider serves a job of a transcription.
 *
 * Spelled out rather than derived from the role's name by swapping an underscore for a hyphen. **Both
 * spellings agree for both of today's jobs**, so this is a choice about what happens next rather than a
 * bug being fixed — and the test below pins the mapping without being able to tell the two apart, which
 * is worth saying so nobody reads it as proof the derivation is wrong. What it buys: a third job whose
 * name does not follow the pattern is a compile error here instead of a silently wrong capability and a
 * picker that offers nothing. */
export function capabilityFor(role: TranscriberRoleName): AiCapability {
  return role === "speech_to_text" ? "speech-to-text" : "language-model";
}

/** The models a job of a transcriber this deployment runs can use.
 *
 * Filtered on what the server said serves the job (`provider_kinds`) rather than on a list written here,
 * so the picker offers exactly what a save would accept. A model on a kind the server did not name would
 * be an option whose only outcome is a refusal. */
export function modelsFor(models: AiModel[], role: TranscriberRoleDescription): AiModel[] {
  const capability = capabilityFor(role.role);
  return models.filter(
    (model) =>
      model.capability === capability && role.provider_kinds.includes(model.provider_kind),
  );
}

/** Why the form cannot be saved, in a sentence an administrator can act on, or null when it can.
 *
 * Checked in the order an administrator fills the form in, so the message is about what they are looking
 * at rather than about the first field that happens to be wrong. */
export function transcriberProblem(
  form: TranscriberForm,
  hasStoredSecret: boolean,
  runsTranscription: boolean,
): string | null {
  if (form.kind === "hosted") {
    if (!runsTranscription) {
      return "This deployment runs no transcription of its own. Deploy the voice runtime, or point the transcriber at a service somebody else runs.";
    }
    const configured = form.speechToText.trim();
    const local = form.localSpeechToText.trim();
    if (configured && local) {
      return "A transcriber hears the call with one recogniser, not two: choose either one of this organisation's or a model the runtime loads itself.";
    }
    if (!configured && !local) {
      return "Choose what hears the call: one of this organisation's recognisers, or a model the runtime loads itself.";
    }
    if (local && local.length > MAX_LOCAL_MODEL_LENGTH) {
      return `A model identifier can be at most ${MAX_LOCAL_MODEL_LENGTH} characters.`;
    }
    if (local && /\s/.test(local)) {
      return "A model identifier holds no spaces, which is how every one of them is spelled.";
    }
    return null;
  }
  const endpoint = form.endpoint.trim();
  if (!endpoint) return "Give the address the media engine should stream a transcribed call to.";
  if (endpoint.length > MAX_ENDPOINT_LENGTH) {
    return `The address can be at most ${MAX_ENDPOINT_LENGTH} characters.`;
  }
  const parsed = parseEndpoint(endpoint);
  if (!parsed) {
    return "The address has to be a WebSocket address: wss://host/path, or ws:// to a loopback address.";
  }
  if (!parsed.secure && !isLoopback(parsed.host)) {
    return `ws:// sends every caller's voice across the network in clear text. Use wss://, or run the transcriber beside the PBX and reach it on 127.0.0.1.`;
  }
  const secret = form.secret.trim();
  if (secret && secret.length < MIN_SECRET_LENGTH) {
    return `The secret needs at least ${MIN_SECRET_LENGTH} characters: it is the whole of what tells this transcriber's transcripts from a stranger's.`;
  }
  // Not a refusal: a transcriber still being set up legitimately has none yet, and the server refuses the
  // posted transcript rather than the setting. The page says so as a warning instead.
  if (!secret && !hasStoredSecret) return null;
  return null;
}

/** What an administrator should be warned about even though the form can be saved. */
export function transcriberWarning(
  form: TranscriberForm,
  hasStoredSecret: boolean,
  storedKind: TranscriberKind | null,
): string | null {
  if (form.kind === "hosted") {
    // **Two warnings, and the order matters.** Losing a credential is the one with a consequence an
    // administrator cannot undo by changing a field back.
    if (hasStoredSecret) {
      return "Saving this as a transcriber the PBX runs discards the secret the current one proves itself with: one the PBX runs holds none, because it authenticates as the deployment's own runtime. Turning it back needs a new secret.";
    }
    if (!form.languageModel.trim()) {
      return "No language model is chosen, so nothing is ever sent to one. A flow step that asks for a summary gets the transcript without it, and says so in the log.";
    }
    return null;
  }
  if (storedKind === "hosted") {
    return "Saving this as a transcriber somebody else runs sends every transcribed call's audio to the address above instead of to this deployment's own runtime.";
  }
  if (form.secret.trim() || hasStoredSecret) return null;
  return "Without a secret nothing can tell this transcriber's transcripts from a stranger's, so the PBX will refuse every transcript it posts. Calls will not be transcribed until you set one.";
}

/** The form as the server takes it.
 *
 * Only the fields the chosen kind has: the server refuses an address on one it runs and a recogniser on
 * one somebody else runs, so sending the other kind's leftovers would turn a kind change into a refusal.
 * An empty secret is sent as null, which keeps the stored one — the server has no way to tell "leave it
 * alone" from "" otherwise, and clearing a credential by leaving a field blank is not a thing anybody
 * means to do. */
export function transcriberSettings(form: TranscriberForm): TranscriberSettings {
  if (form.kind === "hosted") {
    const configured = form.speechToText.trim();
    const local = form.localSpeechToText.trim();
    const summariser = form.languageModel.trim();
    return {
      kind: "hosted",
      speech_to_text: configured ? configured : null,
      local_speech_to_text: configured ? null : local ? local : null,
      language_model: summariser ? summariser : null,
    };
  }
  const secret = form.secret.trim();
  return {
    kind: "endpoint",
    endpoint: form.endpoint.trim(),
    secret: secret ? secret : null,
  };
}
