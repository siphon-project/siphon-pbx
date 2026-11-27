// The organisation's translator, and the one the operator provides, as forms: the pure half, so it can be
// tested without rendering anything.
//
// **Nothing translates a call yet.** A translator is a WebSocket service the media engine will dial with both
// parties of a connected call, hearing each and speaking the other's words in the other's language. These
// pages only configure it: where it is, the secret it proves itself with, and the sample rate it takes. The
// flow step that uses it comes later, and the pages say so rather than offering a switch.
//
// An organisation has one, with no name, for the reason a transcriber has none: a flow step will name no
// translator, so which service does the work is the organisation's setting and not the flow's. The operator
// may provide one for every organisation; the organisation's own comes first while the operator lets it have
// one, and is ignored (kept, not deleted) while the operator does not.
//
// The address rule is restated in the browser as a third copy, after Rust and the database, so an
// administrator is told while typing: both parties' voices cross it, so it is wss:// anywhere, or ws:// only to
// a loopback address written out.

import type {
  DeploymentTranslator,
  DeploymentTranslatorSettings,
  ProvidedTranslator,
  Translator,
  TranslatorSettings,
} from "./api/types";
import { MIN_SECRET_LENGTH, MAX_ENDPOINT_LENGTH, isLoopback, parseEndpoint } from "./transcription";

/** The sample rates the media engine's split stream takes, in hertz. The server serves the same list
 *  (`sample_rates`), which is what the picker offers; this is only what a form starts from. */
export const SAMPLE_RATES = [8000, 16000, 24000, 48000] as const;

/** What a translator takes unless it says otherwise. */
export const DEFAULT_SAMPLE_RATE = 16000;

/** The error code of an organisation's save while the operator lets organisations use only its own. */
export const PROVIDED_BY_DEPLOYMENT = "translators_provided_by_deployment";

/** The form, for either owner. `secret` is write-only: blank leaves the stored one alone. */
export interface TranslatorForm {
  endpoint: string;
  secret: string;
  sampleRate: number;
}

/** The operator's form: the same, and whether organisations may set a translator of their own. */
export interface DeploymentTranslatorForm extends TranslatorForm {
  organisationsMayAdd: boolean;
}

export function blankTranslatorForm(): TranslatorForm {
  return { endpoint: "", secret: "", sampleRate: DEFAULT_SAMPLE_RATE };
}

export function blankDeploymentTranslatorForm(): DeploymentTranslatorForm {
  return { ...blankTranslatorForm(), organisationsMayAdd: true };
}

/** The form for a translator already stored. Never its secret: there is no way to read one back. */
export function translatorFormFor(stored: Translator): TranslatorForm {
  return { endpoint: stored.endpoint, secret: "", sampleRate: stored.sample_rate };
}

export function deploymentTranslatorFormFor(stored: DeploymentTranslator): DeploymentTranslatorForm {
  return {
    endpoint: stored.endpoint,
    secret: "",
    sampleRate: stored.sample_rate,
    organisationsMayAdd: stored.organisations_may_add_translators,
  };
}

/** Why the address and secret cannot be saved, in a sentence to act on, or null. The server checks
 *  everything again; this only says so while somebody is typing. */
function addressProblem(form: TranslatorForm, secretRequired: boolean, hasStoredSecret: boolean): string | null {
  const endpoint = form.endpoint.trim();
  if (!endpoint) return "Give the address the media engine should dial for a translated call.";
  if (endpoint.length > MAX_ENDPOINT_LENGTH) {
    return `The address can be at most ${MAX_ENDPOINT_LENGTH} characters.`;
  }
  const parsed = parseEndpoint(endpoint);
  if (!parsed) {
    return "The address has to be a WebSocket address: wss://host/path, or ws:// to a loopback address.";
  }
  if (!parsed.secure && !isLoopback(parsed.host)) {
    return "ws:// sends both parties' voices across the network in clear text. Use wss://, or run the translator beside the PBX and reach it on 127.0.0.1.";
  }
  const secret = form.secret.trim();
  if (secret && secret.length < MIN_SECRET_LENGTH) {
    return `The secret needs at least ${MIN_SECRET_LENGTH} characters: it is the whole of what proves it is the translator that was configured.`;
  }
  if (secretRequired && !secret && !hasStoredSecret) return "Give it a secret.";
  return null;
}

/** Why an organisation's form cannot be saved, or null. A translator with no secret is a legitimate
 *  intermediate state (one on loopback still being set up), so none is required. */
export function translatorProblem(form: TranslatorForm, rates: readonly number[] = SAMPLE_RATES): string | null {
  const problem = addressProblem(form, false, false);
  if (problem) return problem;
  return rates.includes(form.sampleRate) ? null : `The sample rate is one of ${rates.join(", ")} hertz.`;
}

/** Why the operator's form cannot be saved, or null. The operator's always has a secret, because it serves
 *  every organisation's calls. */
export function deploymentTranslatorProblem(
  form: TranslatorForm,
  hasStoredSecret: boolean,
  rates: readonly number[] = SAMPLE_RATES,
): string | null {
  const problem = addressProblem(form, true, hasStoredSecret);
  if (problem) return problem;
  return rates.includes(form.sampleRate) ? null : `The sample rate is one of ${rates.join(", ")} hertz.`;
}

/** The form as the server takes it. An empty secret is sent as null, which keeps the stored one. */
export function translatorSettings(form: TranslatorForm): TranslatorSettings {
  const secret = form.secret.trim();
  return {
    endpoint: form.endpoint.trim(),
    secret: secret ? secret : null,
    sample_rate: form.sampleRate,
  };
}

export function deploymentTranslatorSettings(form: DeploymentTranslatorForm): DeploymentTranslatorSettings {
  return {
    ...translatorSettings(form),
    organisations_may_add_translators: form.organisationsMayAdd,
  };
}

/** What an organisation's page says about the operator's translator and its own, in one sentence. */
export function whoseTranslator(stored: Translator | null, provided: ProvidedTranslator | null): string {
  if (!provided) return stored ? "This organisation's own translator is used." : "No translator is set up.";
  if (!provided.organisations_may_add_translators) {
    return stored
      ? "The operator provides a translator and lets organisations use only that one, so this organisation's own is kept but not used."
      : "The operator provides a translator and lets organisations use only that one.";
  }
  return stored
    ? "This organisation's own translator is used, ahead of the one the operator provides."
    : "The operator provides a translator, which is used because this organisation has none of its own.";
}

/** Whether an organisation may save a translator of its own: no while the operator limits it to its own. */
export function mayAddTranslator(provided: ProvidedTranslator | null | undefined): boolean {
  return provided?.organisations_may_add_translators ?? true;
}
