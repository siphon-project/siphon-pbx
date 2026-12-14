// Linking the signed-in person to the organisation's identity provider, and the names people go by, as the
// You and Users pages need them. The server decides everything; nothing here is a gate.

import type { LinkStatus } from "./api/types";
import { appUrl } from "./base";

/** Where the browser goes to start a link (a navigation, not an API call: it ends at the provider). */
export const linkStartUrl = (): string => appUrl("/api/v1/session/identity-provider/link/start");

/** How a person is told apart in a list: the name, and the address beside it so two of the same name differ. */
export function personLabel(person: { name: string; email: string }): string {
  return `${person.name} (${person.email})`;
}

/** The longest a display name may be, as the server bounds every name. */
export const MAX_NAME_CHARS = 80;

/** What stops a display name being saved, or null. The server checks it again. */
export function nameProblem(name: string): string | null {
  const trimmed = name.trim();
  if (trimmed === "") return "Give the person a name.";
  if ([...trimmed].length > MAX_NAME_CHARS) return `A name may have at most ${MAX_NAME_CHARS} characters.`;
  return null;
}

/** What the You page offers for a link status: starting one, unlinking, or the reason it cannot. */
export function linkOffer(status: LinkStatus): { canLink: boolean; canUnlink: boolean; unlinkBlocked: boolean } {
  return {
    canLink: !status.linked && status.offered,
    canUnlink: status.linked && status.can_unlink,
    unlinkBlocked: status.linked && !status.can_unlink,
  };
}

/** What the provider's answer left in the query of `/you`: the state of a link to finish, or the code of a
 *  refusal, and the search without either so a reload does not finish it again. */
export function linkReturn(search: string): { state: string | null; error: string | null; rest: string } {
  const query = new URLSearchParams(search);
  const state = query.get("link");
  const error = query.get("link_error");
  query.delete("link");
  query.delete("link_error");
  const rest = query.toString();
  return { state: state ? state.slice(0, 256) : null, error: error ? error.slice(0, 64) : null, rest: rest ? `?${rest}` : "" };
}
