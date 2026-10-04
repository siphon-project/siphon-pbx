// The organisation's transcriber, as a form: the pure half, so it can be tested without rendering
// anything.
//
// **What a transcriber is, and why it has no name.** A flow's Transcribe step names nothing: which
// recogniser does the work is the organisation's own setting rather than the flow's, so a published flow
// version holds no id to go stale when it is changed. That is the opposite of a voice bot, which is named
// because what a flow chooses there is *which bot takes the call*. So this page configures one thing, not
// a list.
//
// **The disclosure comes from the server and this module does not write one.** What a transcribed call
// sends is a property of the code that sends it, so the sentence travels with the record
// (`TranscriberSettingsRead.sends`) and the page prints it as it stands. A sentence written here would be
// a second copy, free to drift into the text-to-speech wording — which would be technically true and
// useless, because writing a prompt sends one sentence an administrator typed, once, and this sends both
// parties' voices for as long as the call lasts.
//
// The one rule restated in the browser rather than only on the server: a caller's voice may cross a
// network in the clear only to a loopback address written out. The server refuses anything else in Rust
// and again in a database constraint, so this is the third copy — and it is here so an administrator is
// told while they are typing rather than after they submit.

import type { TranscriberSettings } from "./api/types";

/** The form. `secret` is write-only: blank leaves the stored one alone. */
export interface TranscriberForm {
  endpoint: string;
  secret: string;
}

/** The shortest secret the server will take. Restated so the browser can say so first. */
export const MIN_SECRET_LENGTH = 16;

/** The longest endpoint the server will take, matching the column. */
export const MAX_ENDPOINT_LENGTH = 512;

export function blankTranscriberForm(): TranscriberForm {
  return { endpoint: "", secret: "" };
}

/** The form for a transcriber already stored. Never its secret: there is no way to read one back. */
export function formFor(endpoint: string): TranscriberForm {
  return { endpoint, secret: "" };
}

/** Whether `host` is a loopback address written out. A name is not one, however it usually resolves —
 *  which is the whole point: `localhost` can be made to resolve anywhere. */
function isLoopback(host: string): boolean {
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

/** Why the form cannot be saved, in a sentence an administrator can act on, or null when it can.
 *
 * Checked in the order an administrator fills the form in, so the message is about what they are looking
 * at rather than about the first field that happens to be wrong. */
export function transcriberProblem(form: TranscriberForm, hasStoredSecret: boolean): string | null {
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
): string | null {
  if (form.secret.trim() || hasStoredSecret) return null;
  return "Without a secret nothing can tell this transcriber's transcripts from a stranger's, so the PBX will refuse every transcript it posts. Calls will not be transcribed until you set one.";
}

/** The form as the server takes it. An empty secret is sent as null, which keeps the stored one — the
 *  server has no way to tell "leave it alone" from "" otherwise, and clearing a credential by leaving a
 *  field blank is not a thing anybody means to do. */
export function transcriberSettings(form: TranscriberForm): TranscriberSettings {
  const secret = form.secret.trim();
  return {
    endpoint: form.endpoint.trim(),
    secret: secret ? secret : null,
  };
}
