// One of an organisation's announcement endpoints, as a form: the pure half, so it can be tested without
// rendering anything.
//
// An endpoint is where a remote announcement block asks for the audio to play. The server is the authority
// on what an address may be (it also screens where it leads, under the operator's policy); the checks here
// only tell an administrator what is wrong while they type, and never say an address is fine.

import type {
  AnnouncementEndpoint,
  AnnouncementEndpointSettings,
  AnnouncementEndpointTest,
  VoiceBotContext,
} from "./api/types";
import { MAX_NAME_LENGTH } from "./voiceBot";

export interface AnnouncementEndpointForm {
  name: string;
  url: string;
  /** Write-only: blank leaves the stored token alone unless `clearToken` is set. */
  token: string;
  /** Remove the stored token. Ignored while a new one is typed, which replaces it. */
  clearToken: boolean;
  context: VoiceBotContext;
}

/** A blank form. The context starts at `full`, as the server's default does: the point of an endpoint is to
 *  be told which call it is answering. */
export function blankEndpointForm(): AnnouncementEndpointForm {
  return { name: "", url: "", token: "", clearToken: false, context: "full" };
}

/** The form for an endpoint that exists. The token is never sent back, so it starts blank. */
export function endpointForm(endpoint: AnnouncementEndpoint | null): AnnouncementEndpointForm {
  if (!endpoint) return blankEndpointForm();
  return { ...blankEndpointForm(), name: endpoint.name, url: endpoint.url, context: endpoint.context };
}

/** The host of an `https://` address, or null when it names none. */
export function endpointHost(url: string): string | null {
  const match = /^https:\/\/([^/?#]+)/i.exec(url.trim());
  if (!match?.[1]) return null;
  const authority = match[1];
  if (authority.startsWith("[")) {
    const closed = authority.indexOf("]");
    return closed > 1 ? authority.slice(0, closed + 1) : null;
  }
  return authority.split(":")[0] || null;
}

/** What is wrong with the form, in the order an administrator would fix it. Empty when it may be sent. */
export function endpointProblems(form: AnnouncementEndpointForm): string[] {
  const problems: string[] = [];
  const name = form.name.trim();
  if (!name) {
    problems.push("Give the endpoint a name, so a flow's block can tell it from the others.");
  } else if ([...name].length > MAX_NAME_LENGTH) {
    problems.push(`A name may have at most ${MAX_NAME_LENGTH} characters.`);
  }
  const url = form.url.trim();
  if (!url) {
    problems.push("Give the address the audio is asked for at.");
  } else if (!/^https:\/\//i.test(url)) {
    problems.push("The audio is asked for over https only: give an https:// address.");
  } else if (/^https:\/\/[^/?#]*@/i.test(url)) {
    problems.push("The address must not carry a user name or a password: give the credential as a token.");
  } else if (endpointHost(url) === null) {
    problems.push("The address names no host.");
  }
  return problems;
}

/**
 * What the server is sent. The token follows the server's three-way rule: left out keeps the stored one,
 * `null` removes it, a string replaces it. A typed token wins over "remove".
 */
export function endpointSettings(form: AnnouncementEndpointForm): AnnouncementEndpointSettings {
  const settings: AnnouncementEndpointSettings = {
    name: form.name.trim(),
    url: form.url.trim(),
    context: form.context,
  };
  if (form.token !== "") settings.bearer_token = form.token;
  else if (form.clearToken) settings.bearer_token = null;
  return settings;
}

/** One line for the outcome of a test, in plain words: what played, or why it did not. */
export function testSummary(outcome: AnnouncementEndpointTest): string {
  if (outcome.ok) {
    const seconds = ((outcome.duration_ms ?? 0) / 1000).toFixed(1);
    const channels = outcome.channels === 1 ? "mono" : `${outcome.channels ?? "?"} channels`;
    return `Plays: ${seconds} s, ${outcome.sample_rate ?? "?"} Hz, ${channels}.`;
  }
  const status = outcome.status_code === undefined ? "" : ` (it answered ${outcome.status_code})`;
  return `Does not play${status}: ${outcome.error ?? "no reason was given"}`;
}
