// Signing in through an organisation's identity provider, as the sign-in page needs it: what to offer for the
// ways in the organisation allows, where the browser goes to start, and what to say when the provider's
// answer came back refused. The server decides everything; nothing here is a gate.

import type { SignInMethods } from "./api/types";
import { appUrl } from "./base";

/** What a hostname offers until the server has said: the way it always was, before any provider. */
export const DEFAULT_METHODS: SignInMethods = { password: true, passkey: true, oidc: false };

/** Where the browser goes to start a sign-in at the provider (a navigation, not an API call). `returnTo` is
 *  a path on this site; the server believes nothing else. */
export function oidcStartUrl(returnTo: string): string {
  return appUrl(`/api/v1/session/oidc/start?return=${encodeURIComponent(returnTo)}`);
}

/** The sentence for each code the provider's callback (or the start) sends the browser back with, in
 *  `?oidc_error=<code>`. */
const ERRORS: Record<string, string> = {
  oidc_expired: "That sign-in took too long or was already used. Start again.",
  oidc_denied: "Your organisation's account refused the sign-in, or it was cancelled.",
  oidc_failed: "The sign-in could not be verified. Try again, and ask an administrator if it keeps failing.",
  oidc_unavailable: "Your organisation's identity provider could not be reached. Try again in a moment.",
  oidc_not_allowed: "This organisation does not allow signing in that way.",
  oidc_no_account: "There is no account for you here yet. Ask an administrator to invite you.",
  oidc_unverified_email:
    "An account here uses your e-mail address, but your identity provider does not vouch for it. Verify the address there, or ask an administrator.",
  oidc_email_missing:
    "Your identity provider did not share an e-mail address, which is needed to find or create your account here.",
  oidc_linked_elsewhere:
    "The account with your e-mail address here is already linked to another person at your identity provider. Ask an administrator.",
  oidc_busy: "Too many sign-ins are waiting just now. Try again in a minute.",
};

/** What the sign-in page says about `code`; any code this page does not know gets the general sentence. */
export function oidcErrorMessage(code: string): string {
  return ERRORS[code] ?? "Signing in through your organisation's account did not work. Try again, and ask an administrator if it keeps failing.";
}

/** The refusal the browser came back with, if any: the `oidc_error` of the query, and the rest of the
 *  location, which is where to go on to once signed in (without it, so a reload is not told again). */
export function oidcReturn(location: { pathname: string; search: string }): { error: string | null; returnTo: string } {
  const query = new URLSearchParams(location.search);
  const error = query.get("oidc_error");
  query.delete("oidc_error");
  const rest = query.toString();
  return { error: error ? error.slice(0, 64) : null, returnTo: rest ? `${location.pathname}?${rest}` : location.pathname };
}

/** Which of the three ways in a sign-in page shows for `methods`, and which is the one primary action. The
 *  provider's button is the primary action only where it is the one way in. */
export function offers(methods: SignInMethods): { form: boolean; passkey: boolean; provider: boolean; providerIsPrimary: boolean } {
  return {
    form: methods.password,
    passkey: methods.passkey,
    provider: methods.oidc,
    providerIsPrimary: methods.oidc && !methods.password,
  };
}

/** Whether the organisation allows its identity provider and nothing else: the one setting that locks
 *  everybody out when the provider is down, and the one an operator can undo. */
export function providerOnly(methods: SignInMethods): boolean {
  return methods.oidc && !methods.password && !methods.passkey;
}
