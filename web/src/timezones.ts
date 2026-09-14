// IANA time zone names for pickers, from the browser; the server checks every name against its own
// zone database, so an unusual browser list can only offer less, never something invalid.

const FALLBACK = ["UTC", "Europe/Amsterdam", "Europe/London", "America/New_York", "America/Los_Angeles", "Asia/Tokyo"];

/** The zone the browser is in, as the starting choice for a new organisation. */
export function browserZone(): string {
  return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
}

export function timeZones(current?: string): string[] {
  const supported = (Intl as { supportedValuesOf?: (key: string) => string[] }).supportedValuesOf;
  const zones = supported ? supported("timeZone") : FALLBACK;
  const all = new Set(zones);
  all.add("UTC");
  if (current) all.add(current);
  return [...all].sort();
}
