// Where an organisation stands as the operator sees it, and which of disabling, enabling and deleting the
// console offers for it. The server decides each of them again; this only keeps the console from offering
// what it would refuse.

import type { OrganisationRecord } from "./api/types";

/** The one thing to know about an organisation at a glance: whether it is disabled, and otherwise what, if
 *  anything, it is waiting for. */
export function progress(organisation: OrganisationRecord): { className: string; label: string } {
  if (organisation.disabled_at) return { className: "pill crit", label: "Disabled" };
  if (organisation.hostnames.length === 0) return { className: "pill warn", label: "No hostname" };
  if (organisation.has_administrator) return { className: "pill ok", label: "Set up" };
  if (organisation.open_invite) return { className: "pill live", label: "Invited" };
  return { className: "pill idle", label: "Not invited" };
}

/** What the console offers to do with an organisation's service. Deleting takes two deliberate steps, as the
 *  server requires: disable it first, then delete it. */
export function serviceActions(organisation: OrganisationRecord): { disable: boolean; enable: boolean; delete: boolean } {
  const disabled = organisation.disabled_at !== null;
  return { disable: !disabled, enable: disabled, delete: disabled };
}
