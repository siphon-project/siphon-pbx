// The operator's own identifier for an organisation, as the console checks it before sending it. The server
// is what decides (`tenants::check_external_ref`); this only says why a value would be refused, beside the
// field, so a typo is caught before the round trip.

/** Whether an organisation can still be given an external reference. Once set it is neither changed nor
 *  removed (the server answers 409), because other systems find the organisation by it. */
export function externalRefIsOpen(record: { external_ref: string | null }): boolean {
  return record.external_ref === null;
}

/** The longest external reference, in characters: the server's own limit. */
export const MAX_EXTERNAL_REF = 128;

/** A value typed into the field, read: what would be stored (null when nothing was typed), or why it would
 *  be refused. */
export type ExternalRefInput = { value: string | null; problem: null } | { value: null; problem: string };

export function readExternalRef(typed: string): ExternalRefInput {
  const trimmed = typed.trim();
  if (trimmed === "") return { value: null, problem: null };
  if (trimmed.length > MAX_EXTERNAL_REF) {
    return { value: null, problem: `At most ${MAX_EXTERNAL_REF} characters.` };
  }
  // Printable ASCII: a space, then everything from `!` to `~`.
  if (!/^[ -~]+$/.test(trimmed)) {
    return { value: null, problem: "Letters, digits, spaces and punctuation only (printable ASCII)." };
  }
  return { value: trimmed, problem: null };
}
