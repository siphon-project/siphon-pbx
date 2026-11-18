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
  ProvidedAnnouncementEndpoint,
  VoiceBotContext,
} from "./api/types";
import { MAX_NAME_LENGTH } from "./voiceBot";

export interface AnnouncementEndpointForm {
  name: string;
  url: string;
  context: VoiceBotContext;
}

/** A blank form. The context starts at `full`, as the server's default does: the point of an endpoint is to
 *  be told which call it is answering. */
export function blankEndpointForm(): AnnouncementEndpointForm {
  return { name: "", url: "", context: "full" };
}

/** The form for an endpoint that exists. */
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
    problems.push("The address must not carry a user name or a password: requests are signed, so it needs no credential.");
  } else if (endpointHost(url) === null) {
    problems.push("The address names no host.");
  }
  return problems;
}

/** What the server is sent. The signing secret is not here: the server makes it and shows it once. */
export function endpointSettings(form: AnnouncementEndpointForm): AnnouncementEndpointSettings {
  return { name: form.name.trim(), url: form.url.trim(), context: form.context };
}

/** Whether the endpoint cannot be asked yet: it predates signing and has no secret to sign with. */
export function needsSigningSecret(endpoint: AnnouncementEndpoint): boolean {
  return !endpoint.has_signing_secret;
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

/** What the designer's endpoint picker calls the operator's endpoint: its name, marked as not the organisation's own. */
export function providedEndpointLabel(name: string): string {
  return `${name} (provided by the operator)`;
}

/** Whether the organisation may add endpoints of its own: yes unless the operator provides one and says no. */
export function mayAddEndpoints(provided: ProvidedAnnouncementEndpoint | null): boolean {
  return provided === null || provided.organisations_may_add_endpoints;
}
