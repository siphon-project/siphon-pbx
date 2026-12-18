import type { DeviceCredential, ExtensionRegistration, NewDeviceCredential } from "./api/types";

/** How long a new device credential works, as the form offers it. `null` is no expiry. */
export const DEVICE_LIFETIMES: { key: string; label: string; ttl_secs: number | null }[] = [
  { key: "never", label: "Never expires", ttl_secs: null },
  { key: "1d", label: "1 day", ttl_secs: 86_400 },
  { key: "7d", label: "7 days", ttl_secs: 7 * 86_400 },
  { key: "30d", label: "30 days", ttl_secs: 30 * 86_400 },
];

/** The body for issuing a device credential: `{}` for neither a label nor an expiry. */
export function newDevice(label: string, lifetimeKey: string): NewDeviceCredential {
  const device: NewDeviceCredential = {};
  const name = label.trim();
  if (name !== "") device.label = name;
  const ttl = DEVICE_LIFETIMES.find((lifetime) => lifetime.key === lifetimeKey)?.ttl_secs ?? null;
  if (ttl !== null) device.ttl_secs = ttl;
  return device;
}

/** Whether a binding registered with this device's username is held right now. A binding that carries no
 *  `auth_username` (a siphon-sip older than the one that reports it) matches no device. */
export function deviceRegistered(device: DeviceCredential, registration: ExtensionRegistration | undefined): boolean {
  return (registration?.contacts ?? []).some((contact) => contact.auth_username === device.username);
}
