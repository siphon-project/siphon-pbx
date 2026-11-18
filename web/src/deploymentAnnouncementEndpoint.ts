// The deployment's announcement endpoint, as the operator's form: the pure half, so it can be tested without
// rendering anything. The server checks everything again (the address is screened under the operator's
// policy there); these only save a round trip for what can be told from here.

import type { DeploymentAnnouncementEndpoint } from "./api/types";
import { endpointHost, endpointProblems, blankEndpointForm } from "./announcementEndpoint";

/** The shortest signing secret an operator may supply, in characters: the server's own minimum. */
export const MIN_SIGNING_SECRET = 32;

/** Why the form cannot be sent yet, or null. A signing secret is optional: blank, the server makes one the
 *  first time and keeps the stored one after. */
export function deploymentEndpointProblem(form: { name: string; url: string; signingSecret: string }): string | null {
  const problems = endpointProblems({ ...blankEndpointForm(), name: form.name, url: form.url });
  if (problems[0]) return problems[0];
  const secret = form.signingSecret.trim();
  if (secret !== "" && [...secret].length < MIN_SIGNING_SECRET) {
    return `A signing secret you supply needs at least ${MIN_SIGNING_SECRET} characters; leave it blank to have one made.`;
  }
  return null;
}

/** What the page says the endpoint does, before anything is set up and once it is. */
export function endpointNotice(stored: DeploymentAnnouncementEndpoint | null): string {
  const rule =
    "A remote announcement block in any organisation may name it beside the organisation's own endpoints. Every request is signed with the secret below.";
  if (stored === null) {
    return `None is set, so no organisation has an endpoint it did not add itself. ${rule}`;
  }
  const host = endpointHost(stored.url) ?? stored.host;
  return `Every call that reaches a block naming it asks ${host} for its audio, whichever organisation the call belongs to. ${rule} An organisation sees its name and nothing else.`;
}

/** Why removing is not offered, or null when it may be tried. The server still refuses it while a flow names
 *  the endpoint, and says which. */
export function removeBlockedReason(stored: DeploymentAnnouncementEndpoint): string | null {
  if (!stored.organisations_may_add_endpoints) {
    return "Not while organisations may not add endpoints of their own: this is the only endpoint they could use. Turn that on first.";
  }
  return null;
}
