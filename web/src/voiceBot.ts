// The voice-bot endpoint an organisation configures, as a form: the pure half, so it can be tested
// without rendering anything.
//
// The one rule worth restating in the browser rather than only in the server: a caller's voice may cross
// a network in the clear only to a loopback address written out. The server refuses anything else in Rust
// and again in a database constraint, so this is the third copy — and it is here so an administrator is
// told while they are typing rather than after they submit.

import type { VoiceBot, VoiceBotSettings } from "./api/types";

/** The endpoint and secret as the form holds them. */
export interface VoiceBotForm {
  endpoint: string;
  /** Write-only: blank leaves the stored one alone. */
  secret: string;
}

/** The shortest secret the server will take. Restated so the browser can say so first. */
export const MIN_SECRET_LENGTH = 16;

export function blankVoiceBotForm(): VoiceBotForm {
  return { endpoint: "", secret: "" };
}

/** The form for an endpoint already configured. The secret is never sent back, so it starts blank. */
export function voiceBotForm(bot: VoiceBot | null): VoiceBotForm {
  return { endpoint: bot?.endpoint ?? "", secret: "" };
}

/** The host part of a `ws://` or `wss://` address, or null when it names none. */
export function endpointHost(endpoint: string): string | null {
  const trimmed = endpoint.trim();
  const match = /^wss?:\/\/([^/?#]+)/i.exec(trimmed);
  if (!match?.[1]) return null;
  const authority = match[1];
  if (authority.startsWith("[")) {
    const closed = authority.indexOf("]");
    return closed > 1 ? authority.slice(0, closed + 1) : null;
  }
  const host = authority.split(":")[0] ?? "";
  return host || null;
}

/** Whether `host` is a loopback address written out. A name is not one, however it usually resolves. */
export function isLoopback(host: string): boolean {
  const bare = host.replace(/^\[/, "").replace(/\]$/, "");
  if (bare === "::1" || bare === "0:0:0:0:0:0:0:1") return true;
  const parts = bare.split(".");
  if (parts.length !== 4 || !parts.every((part) => /^\d{1,3}$/.test(part))) return false;
  return parts[0] === "127" && parts.every((part) => Number(part) <= 255);
}

/**
 * Whether a caller's audio reaching this endpoint is protected: TLS, or a loopback address.
 *
 * The same test the server makes, and the reason it is not a warning: an unprotected endpoint is refused,
 * not discouraged.
 */
export function isProtected(endpoint: string): boolean {
  const trimmed = endpoint.trim();
  if (/^wss:\/\//i.test(trimmed)) return true;
  const host = endpointHost(trimmed);
  return host !== null && isLoopback(host);
}

/** What is wrong with the form, in the order an administrator would fix it. Empty when it may be saved. */
export function voiceBotProblems(form: VoiceBotForm, hasStoredSecret: boolean): string[] {
  const problems: string[] = [];
  const endpoint = form.endpoint.trim();
  if (!endpoint) {
    problems.push("Give the address the media engine should dial, such as wss://bot.example.com/stream.");
    return problems;
  }
  if (!/^wss?:\/\//i.test(endpoint)) {
    problems.push("The address must begin ws:// or wss://.");
  } else if (endpointHost(endpoint) === null) {
    problems.push("The address names no host.");
  } else if (!isProtected(endpoint)) {
    problems.push(
      "That is plain ws:// to a host that is not loopback, so every caller's voice would cross the network in clear text. Use wss://, or run the bot on this machine and reach it over loopback.",
    );
  }
  if (endpoint.includes("?") || endpoint.includes("#")) {
    problems.push("Leave off any query string: the call's own parameters are added to it.");
  }
  if (endpoint.includes("{") || endpoint.includes("}")) {
    problems.push("Braces are placeholders to the media engine, and one it does not know fails the call.");
  }
  if (endpoint.includes("@")) {
    problems.push("The address carries no user name or password; the secret is a setting of its own.");
  }
  const secret = form.secret.trim();
  if (secret && secret.length < MIN_SECRET_LENGTH) {
    problems.push(`A secret needs at least ${MIN_SECRET_LENGTH} characters.`);
  }
  if (secret && /\s/.test(form.secret.trim())) {
    problems.push("A secret cannot hold spaces; check what was pasted.");
  }
  if (!secret && !hasStoredSecret) {
    problems.push("Give the secret the bot will present when it reports, so a stranger's report is refused.");
  }
  return problems;
}

/** The form as the API takes it. A blank secret is sent as none, which keeps the stored one. */
export function voiceBotSettings(form: VoiceBotForm): VoiceBotSettings {
  const secret = form.secret.trim();
  return {
    endpoint: form.endpoint.trim(),
    secret: secret ? secret : null,
  };
}
