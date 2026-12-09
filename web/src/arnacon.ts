// Arnacon app identities as the console reads them, in one pure place so they can be tested.
//
// The server decides what is accepted (`arnacon::check_identity`); the reader here only says why a value
// would be refused before it is sent, and agrees with the server's tests.

const LABEL = /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/;
const DID = /^[0-9]{1,21}$/;

/** An app identity as the server stores it, or null: an ENS-style name, `<label>.<domain>.global` (DNS
 *  labels, at least three, the last `global`, 253 characters at most), or a DID of digits only, at most 21.
 *  Upper case is folded, as the server folds it. */
export function toArnaconIdentity(text: string): string | null {
  const identity = text.trim().toLowerCase();
  if (DID.test(identity)) return identity;
  if (identity.length > 253) return null;
  const labels = identity.split(".");
  if (labels.length < 3 || labels[labels.length - 1] !== "global") return null;
  return labels.every((label) => LABEL.test(label)) ? identity : null;
}

/** What siphon-sip is addressed as for an identity: `sip:<identity>@<domain>`, or null without a domain. */
export function arnaconAddress(identity: string, domain: string | null): string | null {
  return domain ? `sip:${identity}@${domain}` : null;
}
