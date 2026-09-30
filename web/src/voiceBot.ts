// One of an organisation's voice bots, as a form: the pure half, so it can be tested without rendering
// anything.
//
// A bot is a record with a name of its own, which is what a flow's voice block picks it out by on screen;
// the block stores the id, so renaming one changes nothing about a published flow.
//
// The one rule worth restating in the browser rather than only in the server: a caller's voice may cross
// a network in the clear only to a loopback address written out. The server refuses anything else in Rust
// and again in a database constraint, so this is the third copy — and it is here so an administrator is
// told while they are typing rather than after they submit.

import type { VoiceBot, VoiceBotSettings } from "./api/types";

/** The name, endpoint and secret as the form holds them. */
export interface VoiceBotForm {
  name: string;
  endpoint: string;
  /** Write-only: blank leaves the stored one alone. */
  secret: string;
}

/** The shortest secret the server will take. Restated so the browser can say so first. */
export const MIN_SECRET_LENGTH = 16;

/** The longest name the server will take. The same ceiling as every other record an administrator names. */
export const MAX_NAME_LENGTH = 80;

export function blankVoiceBotForm(): VoiceBotForm {
  return { name: "", endpoint: "", secret: "" };
}

/** The form for a bot that exists. The secret is never sent back, so it starts blank. */
export function voiceBotForm(bot: VoiceBot | null): VoiceBotForm {
  return { name: bot?.name ?? "", endpoint: bot?.endpoint ?? "", secret: "" };
}

/**
 * What the flow editor's empty bot option says, given how many bots the organisation has.
 *
 * It says what a voice block naming no bot actually does, and that turns on the number of bots rather than
 * on anything in the flow: with one there is a bot to mean, with several there is not and the flow will not
 * publish, with none the block has nothing to hand the caller to at all.
 *
 * Deliberately not worded as a default worth leaving alone. Leaving it unset is a real state a published
 * version can be in — it is how every voice block drawn before a flow could name one reads — but it is a
 * state that stops working the moment a second bot is added, and the option has to say so.
 */
export function noBotNamedLabel(bots: number): string {
  if (bots === 0) return "Not set — there is no bot to go to";
  if (bots === 1) return "Not set — the call goes to the one bot there is";
  return `Not set — will not publish while there are ${bots} bots`;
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
  const name = form.name.trim();
  if (!name) {
    problems.push("Give the bot a name, so a flow's voice block can tell it from the others.");
  } else if ([...name].length > MAX_NAME_LENGTH) {
    // Counted in code points, the way the server counts it (`chars().count()`), not in UTF-16 units: a
    // name of emoji or of anything outside the basic plane would otherwise be refused here at half the
    // length the server takes.
    problems.push(`A name may have at most ${MAX_NAME_LENGTH} characters.`);
  }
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
    name: form.name.trim(),
    endpoint: form.endpoint.trim(),
    secret: secret ? secret : null,
  };
}
