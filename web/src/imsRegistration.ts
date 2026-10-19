// An IMS line's devices as the console shows them: which of the user's phones are registered to the IMS,
// and over which network. The state itself is the S-CSCF's, reported in its third-party REGISTERs and
// read from `/extensions/ims-registrations`.

import type { ImsDevice, ImsLineRegistrations } from "./api/types";

/** What a device is, for a person: the line's mobile, its desk phone, or a device that did not say. */
export function deviceLabel(device: ImsDevice): string {
  if (device.kind === "mobile") return "Mobile";
  if (device.kind === "desk") return "Desk phone";
  return "Device";
}

/** The network an access type of P-Access-Network-Info (RFC 7315) is, as a person knows it; an access
 *  type with no plain name as it came, and none as null. */
export function accessLabel(access: string | null): string | null {
  if (!access) return null;
  const upper = access.toUpperCase();
  if (upper.startsWith("3GPP-NR")) return "5G";
  if (upper.startsWith("3GPP-E-UTRAN")) return "4G";
  if (upper.startsWith("3GPP-UTRAN")) return "3G";
  if (upper.startsWith("3GPP-GERAN")) return "2G";
  if (upper.startsWith("IEEE-802.11")) return "Wi-Fi";
  return access;
}

const ORDER: Record<string, number> = { mobile: 0, desk: 1 };

/** The devices of a line registered right now, by name, the mobile first. */
export function registeredDevices(line: ImsLineRegistrations): string[] {
  return line.devices
    .filter((device) => device.state === "registered")
    .sort((one, other) => (ORDER[one.kind ?? ""] ?? 2) - (ORDER[other.kind ?? ""] ?? 2))
    .map(deviceLabel);
}
