// WhatsApp Business Calling as the console shows it: what the organisation sets on Meta's side to point a
// business number at this PBX, built in one pure place so it can be tested.
//
// The server decides what is accepted (`whatsapp::check_number`); the reader here only says why a value would
// be refused before it is sent, and agrees with the server's tests.

import type { WhatsAppConnection } from "./api/types";

/** A business number as the server stores it: `+` and 7 to 15 digits, the first not 0, with the separators
 *  RFC 3966 allows (`-`, `.`, `(`, `)`) removed. A space is not one of them. Shorter numbers cannot be one of
 *  the organisation's own numbers, which a bound number has to be. */
export function toWhatsAppNumber(text: string): string | null {
  const trimmed = text.trim();
  if (!trimmed.startsWith("+")) return null;
  const digits = trimmed.slice(1).replace(/[-.()]/g, "");
  return /^[1-9][0-9]{6,14}$/.test(digits) ? `+${digits}` : null;
}

/** The server name Meta is pointed at: the organisation's first hostname, which the SIP TLS listener has a
 *  certificate for. `null` while the organisation has none, since then nothing can be pointed at it. */
export function sipServer(connection: WhatsAppConnection): string | null {
  return connection.hostnames[0] ?? null;
}

/** One thing the organisation does on Meta's side. */
export interface MetaStep {
  title: string;
  detail: string;
}

/** What the organisation sets for a business number in the WhatsApp Business account, with its own values
 *  filled in. Empty until the organisation has a hostname to point at. */
export function metaSteps(connection: WhatsAppConnection): MetaStep[] {
  const server = sipServer(connection);
  if (!server) return [];
  return [
    {
      title: "Turn on calling for the number",
      detail: "In the WhatsApp Business account, enable voice calling for the business number you bound here.",
    },
    {
      title: `Point the number's SIP server at ${server}`,
      detail: `Set the SIP server to ${server} on port ${connection.port}, over TLS. Meta does not present a client certificate, and the server's certificate is a publicly trusted one.`,
    },
    {
      title: "Choose SDES keying",
      detail: "Set the media encryption of the SIP connection to SDES. DTLS keying is not offered by this PBX.",
    },
  ];
}
