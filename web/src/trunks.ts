// A trunk as its form is typed, and the settings the API takes from that. The server checks every
// setting again and has the last word (`trunks::checked`); these checks say what is missing before
// anything is sent.

import { api } from "./api/client";
import type {
  Reading,
  Trunk,
  TrunkAuthentication,
  TrunkCarrierIdentification,
  TrunkDirection,
  TrunkDiversionHeaders,
  TrunkHealth,
  TrunkMedia,
  TrunkRegistration,
  TrunkSettings,
  TrunkTransport,
} from "./api/types";
import { refresh } from "./directory";

/** The one outbound-registration state to show for each trunk, by trunk id, from every node's report.
 *
 *  One node registers a trunk at a time, its owner, so the owner's report is the one shown whenever
 *  `owners` names it and it has reported. A trunk can still have a report from another node: the one it
 *  is moving to, or one it left. Without the owner's, a failure on any node is shown over everything
 *  else, since it is the one somebody has to act on; otherwise the most recent report is. */
export function registrationByTrunk(
  reports: TrunkRegistration[],
  owners: Map<string, string | null> = new Map(),
): Map<string, TrunkRegistration> {
  const shown = new Map<string, TrunkRegistration>();
  const byOwner = (entry: TrunkRegistration) => owners.get(entry.trunk_id) === entry.node;
  for (const report of reports) {
    const held = shown.get(report.trunk_id);
    const failed = (entry: TrunkRegistration) => entry.state === "failed";
    if (
      !held ||
      (byOwner(report) && !byOwner(held)) ||
      (byOwner(report) === byOwner(held) &&
        ((failed(report) && !failed(held)) ||
          (failed(report) === failed(held) && report.updated_at > held.updated_at)))
    ) {
      shown.set(report.trunk_id, report);
    }
  }
  return shown;
}

/** The trunks' health by trunk id. A reading that was not configured or did not answer has no entries, which
 *  [`healthPill`] shows as unknown rather than as a state. */
export function healthByTrunk(reading: Reading<TrunkHealth[]>): Map<string, TrunkHealth> {
  return new Map((reading.value ?? []).map((entry) => [entry.trunk_id, entry]));
}

/** The pill for a trunk's health, or null when there is nothing to say. An inbound-only trunk is never
 *  probed, so it has none; an outbound-capable one whose health could not be read is unknown, never up.
 *  `polled` is false until the first answer, so the cell does not say unknown for a poll still in flight. */
export function healthPill(
  direction: TrunkDirection,
  health: TrunkHealth | undefined,
  polled = true,
): { label: string; tone: "ok" | "warn" | "crit" | "idle" } | null {
  if (direction === "inbound") return null;
  if (!health) return polled ? { label: "unknown", tone: "idle" } : null;
  switch (health.state) {
    case "healthy":
      return { label: "up", tone: "ok" };
    case "checking":
      return { label: "checking", tone: "idle" };
    case "down":
      return {
        label: `down, ${health.checks_missed ?? 0}/${health.failure_threshold ?? 0} missed`,
        tone: "crit",
      };
    case "no_address":
      return { label: "host does not resolve", tone: "warn" };
    case "not_served":
      return null;
  }
}

/** Which node registers each trunk, by trunk id, for [`registrationByTrunk`]. */
export function trunkOwners(trunks: Trunk[]): Map<string, string | null> {
  return new Map(trunks.map((trunk) => [trunk.id, trunk.owner_node]));
}

/** What a node id may be: what the server takes for one (`instances::NodeId`). */
const NODE_ID = /^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$/;

/** How often a registration may be renewed, in seconds. */
export const MIN_REGISTRATION_INTERVAL_SECS = 60;
export const MAX_REGISTRATION_INTERVAL_SECS = 86_400;
/** How often a registration is renewed unless the trunk says otherwise, in seconds. */
export const DEFAULT_REGISTRATION_INTERVAL_SECS = 3600;

export const DIRECTIONS: { value: TrunkDirection; label: string }[] = [
  { value: "both", label: "Inbound and outbound" },
  { value: "inbound", label: "Inbound only" },
  { value: "outbound", label: "Outbound only" },
];

export const TRANSPORTS: { value: TrunkTransport; label: string }[] = [
  { value: "udp", label: "UDP" },
  { value: "tcp", label: "TCP" },
  { value: "tls", label: "TLS" },
];

/** What the carrier recognises a call out by. Which one a carrier needs is a property of that carrier:
 *  one looks its account up by the number, another by the account name, and neither accepts the other. */
export const CARRIER_IDENTIFICATIONS: { value: TrunkCarrierIdentification; label: string; hint: string }[] = [
  {
    value: "number",
    label: "The number we present",
    hint: "The carrier looks the call up by the number it is from. Most carriers work this way.",
  },
  {
    value: "account",
    label: "Our account with the carrier",
    hint: "For a carrier whose account is named after the username, and which refuses a call from anything else. The number to show the called party is sent beside it.",
  },
];

/** Which diversion headers a carrier takes. Both covers every carrier that reads either of them, and
 *  the others are there because a carrier that chokes on one is a real failure mode: an operator has to
 *  be able to work round it without waiting for a release. */
export const DIVERSION_HEADER_SETS: { value: TrunkDiversionHeaders; label: string; hint: string }[] = [
  {
    value: "both",
    label: "History-Info and Diversion",
    hint: "Both, which is what the widest set of carriers reads. History-Info is the standards-track one; Diversion is the one most carriers actually parse.",
  },
  {
    value: "history_info",
    label: "History-Info only",
    hint: "For a carrier that refuses or mis-parses Diversion.",
  },
  {
    value: "diversion",
    label: "Diversion only",
    hint: "For a carrier that refuses or mis-parses History-Info.",
  },
  {
    value: "none",
    label: "Neither",
    hint: "For a carrier that will not take a forwarded call. It still goes out; it simply arrives looking like an ordinary one.",
  },
];

/** What a carrier takes for its media. "auto" is right for almost every carrier; the other two exist
 *  because a carrier that wants the opposite of what its transport suggests is a real failure mode, and
 *  working round it must not need a release. */
export const TRUNK_MEDIA_CHOICES: { value: TrunkMedia; label: string; hint: string }[] = [
  {
    value: "auto",
    label: "From the signalling transport",
    hint: "SRTP for a carrier reached over TLS, plain RTP over UDP or TCP. Right for almost every carrier.",
  },
  {
    value: "plain",
    label: "Plain RTP",
    hint: "For a carrier reached over TLS that nevertheless takes plain RTP. TLS protects the signalling hop and says nothing about the media, so this pairing exists.",
  },
  {
    value: "srtp",
    label: "SRTP",
    hint: "For a carrier reached over UDP or TCP that wants its media encrypted anyway.",
  },
];

/** A trunk's form as typed. Numbers stay text, so a half-typed port stays on screen as it is. */
export interface TrunkForm {
  name: string;
  direction: TrunkDirection;
  host: string;
  port: string;
  transport: TrunkTransport;
  authentication: TrunkAuthentication;
  carrierIdentifiesUsBy: TrunkCarrierIdentification;
  diversionHeaders: TrunkDiversionHeaders;
  media: TrunkMedia;
  username: string;
  password: string;
  realm: string;
  registers: boolean;
  registrationInterval: string;
  /** One network per line. */
  sourceNetworks: string;
  /** The node to register it from whenever that node runs; blank for any. */
  preferredNode: string;
  /** Whether calls out leave from the node that registers it. */
  outboundViaOwner: boolean;
  /** Whether numbers shaped like extensions that no extension here answers go out over it. */
  carriesExtensions: boolean;
  /** An outbound proxy, a SIP URI; blank for none. */
  proxy: string;
  /** The registration number, the user part of the address of record when it is not the username; blank for
   *  none. */
  registrationUser: string;
  /** The most calls at once, as typed; blank for no limit. */
  maxConcurrentCalls: string;
  /** The most new calls a second, as typed; blank for no limit. */
  maxCallsPerSecond: string;
}

/** The highest call limit the server takes, at once or a second. */
export const MAX_CALL_LIMIT = 100_000;

/** A host with a port after it: a name or an IPv4 address, or an IPv6 address in brackets. */
const HOST_WITH_PORT = /^([^\s:[\]]+|\[[^\]]*\]):\d+$/;
/** What an outbound proxy looks like at a glance: a `sip:` or `sips:` URI with something after it. The server
 *  checks the host, the port and the transport. */
const PROXY_SHAPE = /^sips?:\S+$/i;
/** What a registration number may hold, as the server checks it: a SIP user part (RFC 3261 section 25.1) without
 *  `;`, so `@`, `:`, `;`, spaces and anything outside the set are refused. */
const REGISTRATION_USER_SHAPE = /^([A-Za-z0-9_.!~*'()&=+$,?/-]|%[0-9A-Fa-f]{2})+$/;
/** The longest registration number the server takes. */
const MAX_REGISTRATION_USER = 64;
/** What a network looks like at a glance: address characters, then perhaps a prefix. Whether it is
 *  one is the server's to say. */
const NETWORK_SHAPE = /^[0-9a-f.:]+(\/\d{1,3})?$/i;

export function blankTrunkForm(): TrunkForm {
  return {
    name: "",
    direction: "both",
    host: "",
    port: "",
    transport: "udp",
    authentication: "ip",
    carrierIdentifiesUsBy: "number",
    diversionHeaders: "both",
    media: "auto",
    username: "",
    password: "",
    realm: "",
    registers: false,
    registrationInterval: String(DEFAULT_REGISTRATION_INTERVAL_SECS),
    sourceNetworks: "",
    preferredNode: "",
    outboundViaOwner: true,
    carriesExtensions: false,
    proxy: "",
    registrationUser: "",
    maxConcurrentCalls: "",
    maxCallsPerSecond: "",
  };
}

/** A stored trunk's form, to change it: no password, since the stored one is never shown. The port is
 *  shown whenever there is one and blank only when there is none, because a blank port means "found by
 *  DNS (SRV)": blanking a stored port, default or not, would switch the trunk to SRV when it is saved. */
export function trunkForm(trunk: Trunk): TrunkForm {
  return {
    name: trunk.name,
    direction: trunk.direction,
    host: trunk.host,
    port: trunk.port === null ? "" : String(trunk.port),
    transport: trunk.transport,
    authentication: trunk.authentication,
    carrierIdentifiesUsBy: trunk.carrier_identifies_us_by,
    diversionHeaders: trunk.diversion_headers,
    media: trunk.media,
    username: trunk.username ?? "",
    password: "",
    realm: trunk.realm ?? "",
    registers: trunk.registers,
    registrationInterval: String(trunk.registration_interval_secs),
    sourceNetworks: trunk.source_networks.join("\n"),
    preferredNode: trunk.preferred_node ?? "",
    outboundViaOwner: trunk.outbound_via_owner,
    carriesExtensions: trunk.carries_extensions,
    proxy: trunk.proxy ?? "",
    registrationUser: trunk.registration_user ?? "",
    maxConcurrentCalls: trunk.max_concurrent_calls === null ? "" : String(trunk.max_concurrent_calls),
    maxCallsPerSecond: trunk.max_calls_per_second === null ? "" : String(trunk.max_calls_per_second),
  };
}

/** Where a trunk is reached: `sip.example.com:5060`, `[2001:db8::10]:5080`, or the host alone when it
 *  has no port and is found by DNS. */
export function trunkAddress(trunk: Trunk): string {
  return trunk.port === null ? trunk.host : `${trunk.host}:${trunk.port}`;
}

/** A trunk's calls at once as its page says it: `4 of 30 up`, `no limit` — and for a trunk that counts only by
 *  the second, the calls up it counts all the same, since its slots are held either way. */
export function callsAtOnce(trunk: Trunk): string {
  if (trunk.max_concurrent_calls !== null) return `${trunk.calls_up ?? 0} of ${trunk.max_concurrent_calls} up`;
  if (trunk.calls_up !== null) return `no limit (${trunk.calls_up} up)`;
  return "no limit";
}

/** How often a registration is renewed, as a table says it: `every 1 h`, `every 10 min`, `every 90 s`. */
export function renewedEvery(secs: number): string {
  if (secs % 3600 === 0) return `every ${secs / 3600} h`;
  if (secs % 60 === 0) return `every ${secs / 60} min`;
  return `every ${secs} s`;
}

/** Source networks typed one per line: each line trimmed, blank lines dropped. */
export function sourceNetworkLines(text: string): string[] {
  return text
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean);
}

/** A whole number typed as digits, or null for anything else. */
function wholeNumber(text: string): number | null {
  const trimmed = text.trim();
  return /^\d+$/.test(trimmed) ? Number(trimmed) : null;
}

function isRegistrationInterval(secs: number | null): boolean {
  return secs !== null && secs >= MIN_REGISTRATION_INTERVAL_SECS && secs <= MAX_REGISTRATION_INTERVAL_SECS;
}

/** Text as typed into an optional field: trimmed, and null if nothing is left. */
function filled(text: string): string | null {
  return text.trim() || null;
}

/** The settings a form sends. A trunk known by its addresses sends no credentials, whatever was typed
 *  before switching to it. */
export function trunkSettings(form: TrunkForm): TrunkSettings {
  const digest = form.authentication === "digest";
  const registers = digest && form.registers;
  const interval = wholeNumber(form.registrationInterval);
  return {
    name: form.name.trim(),
    direction: form.direction,
    host: form.host.trim(),
    port: wholeNumber(form.port),
    transport: form.transport,
    authentication: form.authentication,
    // A trunk known by its addresses has no account for a carrier to recognise it by, so it presents
    // the number whatever was chosen before switching to it. The server refuses the other pairing.
    carrier_identifies_us_by: digest ? form.carrierIdentifiesUsBy : "number",
    diversion_headers: form.diversionHeaders,
    media: form.media,
    username: digest ? filled(form.username) : null,
    // As typed, spaces and all. Empty is none, which keeps the stored password on a change.
    password: digest && form.password !== "" ? form.password : null,
    realm: digest ? filled(form.realm) : null,
    registers,
    // A trunk that stops registering keeps its interval for when it starts again; one typed out of
    // range before the field was hidden is not sent.
    registration_interval_secs: registers || isRegistrationInterval(interval) ? interval : null,
    source_networks: sourceNetworkLines(form.sourceNetworks),
    // Only a trunk that registers is registered from a node, and the server refuses a pin on any other.
    preferred_node: registers ? filled(form.preferredNode) : null,
    // Only a trunk that registers has a node that registers it, and the server refuses this on any other.
    outbound_via_owner: registers && form.outboundViaOwner,
    // A trunk that only takes calls places none, and the server refuses the setting on one.
    carries_extensions: form.direction !== "inbound" && form.carriesExtensions,
    // Blank is none, which clears a proxy the trunk had.
    proxy: filled(form.proxy),
    // Blank is none, which puts the username back as the address of record's user. A trunk known by its
    // addresses does not register, and the server refuses a number on one.
    registration_user: digest ? filled(form.registrationUser) : null,
    // Blank is no limit, which lifts one the trunk had.
    max_concurrent_calls: wholeNumber(form.maxConcurrentCalls),
    max_calls_per_second: wholeNumber(form.maxCallsPerSecond),
  };
}

/** Why a form cannot be sent yet, in the order to fix them; empty when it can. `stored` is the trunk
 *  being changed, whose password a change without one keeps. */
export function trunkProblems(form: TrunkForm, stored: Trunk | null): string[] {
  const problems: string[] = [];
  if (!form.name.trim()) problems.push("Give the trunk a name.");
  const host = form.host.trim();
  if (!host) problems.push("Give the host: a DNS name or an IP address.");
  else if (HOST_WITH_PORT.test(host)) problems.push("Give the port in its own field, not after the host.");
  const proxy = form.proxy.trim();
  if (proxy && !PROXY_SHAPE.test(proxy)) {
    problems.push("Give the outbound proxy as a SIP URI, such as sip:sbc.example.com:5060;transport=udp.");
  }
  const registrationUser = form.authentication === "digest" ? form.registrationUser.trim() : "";
  if (registrationUser && !REGISTRATION_USER_SHAPE.test(registrationUser)) {
    problems.push(
      "The registration number is a SIP user part: letters, digits and -_.!~*'()&=+$,?/ (a leading + is fine), with no @, : or ; and no spaces.",
    );
  } else if (registrationUser.length > MAX_REGISTRATION_USER) {
    problems.push(`The registration number may have at most ${MAX_REGISTRATION_USER} characters.`);
  }
  const port = wholeNumber(form.port);
  if (form.port.trim() && (port === null || port < 1 || port > 65_535)) {
    problems.push("The port is a whole number from 1 to 65535.");
  }
  for (const [typed, what] of [
    [form.maxConcurrentCalls, "calls at once"],
    [form.maxCallsPerSecond, "new calls a second"],
  ] as const) {
    const limit = wholeNumber(typed);
    if (typed.trim() && (limit === null || limit < 1 || limit > MAX_CALL_LIMIT)) {
      problems.push(`The limit of ${what} is a whole number from 1 to ${MAX_CALL_LIMIT}, or blank for no limit.`);
    }
  }
  if (form.authentication === "digest") {
    if (!form.username.trim()) problems.push("A trunk with digest authentication needs a username.");
    if (form.password === "" && !stored?.has_password) problems.push("A trunk with digest authentication needs a password.");
    if (form.registers && !isRegistrationInterval(wholeNumber(form.registrationInterval))) {
      problems.push(`A registration is renewed every ${MIN_REGISTRATION_INTERVAL_SECS} to ${MAX_REGISTRATION_INTERVAL_SECS} seconds.`);
    }
    const preferred = form.preferredNode.trim();
    if (form.registers && preferred && !NODE_ID.test(preferred)) {
      problems.push(
        "A node id is letters, digits, dots, underscores and hyphens, starting with a letter or a digit, at most 63 characters.",
      );
    }
  }
  for (const line of sourceNetworkLines(form.sourceNetworks)) {
    if (!NETWORK_SHAPE.test(line)) {
      problems.push(`“${line}” is not a network: give one per line, such as 198.51.100.0/24 or 2001:db8::/32.`);
    }
  }
  return problems;
}

/**
 * Save a trunk, and put the organisation's trunks back into the shared directory.
 *
 * That second half is the point. The Trunks page keeps a list of its own, so it always looked right;
 * the flow editor reads `directory.trunks`, which is loaded once when the app starts and then only when
 * somebody asks for it again. A trunk added here was missing from every Dial out and Divert picker for
 * the rest of the session, and a deleted one went on being offered — the worse half, since a flow could
 * be published naming a trunk that no longer exists.
 */
export async function saveTrunk(stored: Trunk | null, settings: TrunkSettings): Promise<Trunk> {
  const saved = stored ? await api.trunks.update(stored.id, settings) : await api.trunks.create(settings);
  await refresh("trunks");
  return saved;
}

/** Delete a trunk, and take it out of the shared directory, for the same reason. */
export async function removeTrunk(id: string): Promise<void> {
  await api.trunks.remove(id);
  await refresh("trunks");
}
