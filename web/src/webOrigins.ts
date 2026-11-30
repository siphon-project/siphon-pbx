// The origins an organisation lets open its browser WebSocket SIP, as an administrator types them. The server
// (siphon_pbx_core::websocket_origins) is the judge and has the last word; this applies the same rules so the
// console can say what is wrong before asking, and shows the entry in the one form the server stores:
// lower case, with the scheme's default port left out.

/** The most origins one organisation may list. */
export const MAX_ORIGINS = 32;

const NAME = /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)*$/;

/** Whether a host (an IPv6 address in its brackets) is `localhost` or a loopback address. */
function isLoopback(host: string): boolean {
  if (host === "localhost" || host === "[::1]") return true;
  const octets = host.split(".");
  return octets.length === 4 && octets[0] === "127" && octets.every((octet) => /^[0-9]{1,3}$/.test(octet) && Number(octet) <= 255);
}

/** The origin in stored form, or why it is not one the list takes. */
export function parseOrigin(text: string): { origin: string } | { problem: string } {
  const typed = text.trim();
  const refused = (reason: string) => ({ problem: `${JSON.stringify(typed)} is not an origin: ${reason}` });
  let secure: boolean;
  let rest: string;
  if (typed.startsWith("https://")) {
    secure = true;
    rest = typed.slice("https://".length);
  } else if (typed.startsWith("http://")) {
    secure = false;
    rest = typed.slice("http://".length);
  } else if (typed.toLowerCase() === "null") {
    return refused("null is not an origin");
  } else {
    return refused("it must start with https:// (or http:// for localhost)");
  }
  if (/[/?#]/.test(rest)) return refused("write the scheme, host and port only, with no path, query or trailing slash");
  if (rest.includes("@")) return refused("it carries credentials");
  if (rest.includes("*")) return refused("wildcards are not allowed, list each origin");

  let hostText: string;
  let portText: string | null = null;
  if (rest.startsWith("[")) {
    const close = rest.indexOf("]");
    if (close < 0) return refused("an unclosed [");
    hostText = rest.slice(0, close + 1);
    const after = rest.slice(close + 1);
    if (after !== "") {
      if (!after.startsWith(":")) return refused("junk after the address");
      portText = after.slice(1);
    }
  } else {
    const colon = rest.lastIndexOf(":");
    hostText = colon < 0 ? rest : rest.slice(0, colon);
    portText = colon < 0 ? null : rest.slice(colon + 1);
  }

  let host = hostText.toLowerCase();
  if (!/^[\x00-\x7f]*$/.test(host) || host === "") return refused("the host is not a hostname");
  if (host.startsWith("[")) {
    try {
      host = new URL(`http://${host}`).hostname;
    } catch {
      return refused("the host is not a hostname");
    }
  } else {
    if (host.endsWith(".")) host = host.slice(0, -1);
    const last = host.split(".").pop() ?? "";
    const isAddress = /^[0-9]{1,3}(\.[0-9]{1,3}){3}$/.test(host) && host.split(".").every((octet) => Number(octet) <= 255);
    // A name ending in an all-digit label is a malformed IPv4 address, not a name.
    if (!isAddress && (host.length > 253 || !NAME.test(host) || /^[0-9]+$/.test(last))) {
      return refused("the host is not a hostname");
    }
  }

  let port: number | null = null;
  if (portText !== null) {
    if (!/^[0-9]+$/.test(portText)) return refused("the port is not a number");
    const number = Number(portText);
    if (number === 0 || number > 65535) return refused("the port is out of range");
    if (number !== (secure ? 443 : 80)) port = number;
  }

  if (!secure && !isLoopback(host)) {
    return {
      problem: `${JSON.stringify(typed)} is not an origin this list takes: http is allowed for localhost and loopback addresses only, write https://${host}`,
    };
  }
  return { origin: `${secure ? "https" : "http"}://${host}${port === null ? "" : `:${port}`}` };
}

/** Why a typed origin cannot be added to the list as it stands, or null when it can. */
export function addProblem(text: string, current: string[]): string | null {
  const parsed = parseOrigin(text);
  if ("problem" in parsed) return parsed.problem;
  if (current.includes(parsed.origin)) return `${parsed.origin} is listed already.`;
  if (current.length >= MAX_ORIGINS) return `An organisation may list at most ${MAX_ORIGINS} origins.`;
  return null;
}

/** The list with a typed origin added, in stored form. The text must already have passed [`addProblem`]. */
export function withOrigin(current: string[], text: string): string[] {
  const parsed = parseOrigin(text);
  return "origin" in parsed ? [...current, parsed.origin] : current;
}

/** What the list does, in one sentence. */
export function describeOrigins(origins: string[]): string {
  return origins.length === 0
    ? "No list: any website may open this organisation's browser SIP connection."
    : "Only this organisation's own addresses and the origins below may open a browser SIP connection; any other website gets a 403. A client that is not a browser is not affected.";
}

/** Whether two lists hold the same origins, whatever order they were written in. */
export function sameOrigins(left: string[], right: string[]): boolean {
  return left.length === right.length && [...left].sort().join("\n") === [...right].sort().join("\n");
}
