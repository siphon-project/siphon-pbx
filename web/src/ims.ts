// An IMS public identity as an operator types it. The server canonicalises it and has the last word
// (`siphon_pbx_core::ims_lines::canonical_impu`); this lets the console say what is wrong before asking,
// and shows the form the identity will be stored in.

import { toHostname } from "./hostname";

/** A desk phone's private identity, `user@realm`, or null when it is not one the server takes. */
export function toImpi(text: string): string | null {
  const typed = text.trim();
  const at = typed.indexOf("@");
  if (at <= 0 || at === typed.length - 1 || typed.indexOf("@", at + 1) >= 0) return null;
  if (/[\s<>"\\]/.test(typed)) return null;
  return typed;
}

/**
 * The identity in the server's stored form — `sip:`, the user part as typed, the host lower-cased, no port
 * or parameters — or null when it is not a SIP URI with a user part. A `tel:` URI is not accepted: an IMS
 * line is bound by its SIP public identity, and its number is read off that.
 */
export function toImpu(text: string): string | null {
  let typed = text.trim();
  const open = typed.indexOf("<");
  if (open >= 0) {
    const close = typed.indexOf(">", open);
    typed = close > open ? typed.slice(open + 1, close) : typed.slice(open + 1);
  }
  const match = /^sips?:([^@\s<>"]+)@([^;?\s]+)/i.exec(typed);
  const [userinfo, hostport] = [match?.[1], match?.[2]];
  if (userinfo === undefined || hostport === undefined) return null;
  const user = userinfo.split(";")[0];
  const host = toHostname(hostport.split(":")[0] ?? "");
  if (!user || !host) return null;
  return `sip:${user}@${host}`;
}

/**
 * A conference factory URI in the server's stored form (scheme and host lower-cased, the user part as typed,
 * no port or parameters), or null when it is not a SIP or SIPS URI with a user part. The scheme is kept: the
 * factory is matched on scheme, user and host.
 */
export function toConferenceFactory(text: string): string | null {
  let typed = text.trim();
  const open = typed.indexOf("<");
  if (open >= 0) {
    const close = typed.indexOf(">", open);
    typed = close > open ? typed.slice(open + 1, close) : typed.slice(open + 1);
  }
  const match = /^(sips?):([^@\s<>"]+)@([^;?\s]+)/i.exec(typed);
  const [scheme, userinfo, hostport] = [match?.[1], match?.[2], match?.[3]];
  if (scheme === undefined || userinfo === undefined || hostport === undefined) return null;
  const user = userinfo.split(";")[0];
  const host = toHostname(hostport.split(":")[0] ?? "");
  if (!user || !host) return null;
  return `${scheme.toLowerCase()}:${user}@${host}`;
}
