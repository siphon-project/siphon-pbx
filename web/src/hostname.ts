// A hostname as an operator types it, in the one form siphon-pbx stores and compares: lower case, no
// trailing dot, and an internationalised name in its xn-- form, which the browser works out. The
// server applies the same rules and has the last word; this lets the console say so before asking.

/** A DNS name: labels of letters, digits and inner hyphens, 1 to 63 characters each. */
const NAME = /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)*$/;

/** The hostname in stored form, or null when the text is not a name an organisation can answer on. */
export function toHostname(text: string): string | null {
  const typed = text.trim();
  // Whatever would make it more than a host: a scheme, credentials, a port, a path, an IPv6 address.
  if (!typed || /[\s/:@?#[\]\\%]/.test(typed)) return null;
  let host: string;
  try {
    host = new URL(`http://${typed}`).hostname;
  } catch {
    return null;
  }
  const name = host.endsWith(".") ? host.slice(0, -1) : host;
  const last = name.split(".").pop() ?? "";
  // A name ending in an all-digit label is an IPv4 address, which an organisation does not answer on.
  if (name.length > 253 || !NAME.test(name) || /^[0-9]+$/.test(last)) return null;
  return name;
}
