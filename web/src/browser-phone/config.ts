// What the end-to-end collector tells the browser phone to do, and the one rule about it that is
// not a preference: how long a registration may last.

/**
 * siphon-sip closes a WebSocket that has carried nothing for this long (deploy/e2e/browser.sh and
 * docs/architecture.md name the same figure). A browser that stays registered has to put a request on
 * the connection sooner than that, or it is silently gone and a call to it finds nobody.
 */
export const WEBSOCKET_IDLE_SECONDS = 300;

/**
 * JsSIP refreshes a registration at a random point in the second half of its expiry, up to
 * `expires - 32` seconds for any expiry over 64 (Registrator.js, 3.13.9). So the longest silence on the
 * connection is that, and it has to stay clear of [`WEBSOCKET_IDLE_SECONDS`] by a margin that covers a
 * slow answer and a retry.
 */
export function longestSilenceSeconds(registerExpires: number): number {
  return registerExpires > 64 ? registerExpires - 32 : registerExpires - 5;
}

/** The refresh must leave at least this much of the idle window spare. */
export const IDLE_MARGIN_SECONDS = 120;

export type Action = "call" | "answer";

/** Which candidates the browser may use: `relay` forbids every candidate but a TURN relay's. */
export type IceTransportPolicy = "all" | "relay";

/** An entry of `RTCConfiguration.iceServers`, as `GET /webrtc/ice-servers` gives it. */
export interface IceServerEntry {
  urls: string[];
  username: string;
  credential: string;
}

export interface PhoneConfig {
  /** `wss://<organisation hostname>/sip`. */
  server: string;
  /** The SIP domain, the realm the extension's password is for. */
  realm: string;
  user: string;
  password: string;
  action: Action;
  /** The SIP URI to call, for `call`. */
  target: string | null;
  /** Seconds a registration lasts before JsSIP refreshes it. */
  registerExpires: number;
  /** Seconds to keep a call up once it is established, before the media is measured. */
  talkSeconds: number;
  /** Seconds to wait for something to happen (a call to arrive, an answer) before giving up. */
  waitSeconds: number;
  /** The STUN and TURN servers the peer connection gathers candidates from. Empty gathers host candidates only. */
  iceServers: IceServerEntry[];
  /** `relay` makes every media path go through a TURN relay; `all` is the browser's default. */
  iceTransportPolicy: IceTransportPolicy;
}

export class ConfigError extends Error {}

function text(raw: Record<string, unknown>, name: string): string {
  const value = raw[name];
  if (typeof value !== "string" || value === "") {
    throw new ConfigError(`the phone's ${name} is missing`);
  }
  return value;
}

function seconds(raw: Record<string, unknown>, name: string, fallback: number): number {
  const value = raw[name];
  if (value === undefined) {
    return fallback;
  }
  if (typeof value !== "number" || !Number.isFinite(value) || value <= 0) {
    throw new ConfigError(`the phone's ${name} is not a positive number of seconds`);
  }
  return value;
}

/**
 * The `iceServers` of what `GET /webrtc/ice-servers` answered (`{ "ice_servers": [...] }`). Anything
 * malformed is refused rather than skipped: a server dropped silently is a call that quietly takes a path
 * its network blocks.
 */
export function iceServersFrom(raw: unknown): IceServerEntry[] {
  const list = (raw as { ice_servers?: unknown } | null)?.ice_servers;
  if (!Array.isArray(list)) {
    throw new ConfigError("the phone's ice_servers is not a list");
  }
  return list.map((entry, index) => {
    const fields = (typeof entry === "object" && entry !== null ? entry : {}) as Record<string, unknown>;
    const urls = fields["urls"];
    if (!Array.isArray(urls) || urls.length === 0 || !urls.every((url) => typeof url === "string" && url !== "")) {
      throw new ConfigError(`ice server ${index} has no urls`);
    }
    return { urls: urls as string[], username: text(fields, "username"), credential: text(fields, "credential") };
  });
}

export function parseConfig(raw: unknown): PhoneConfig {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    throw new ConfigError("the phone's configuration is not an object");
  }
  const fields = raw as Record<string, unknown>;
  const action = text(fields, "action");
  if (action !== "call" && action !== "answer") {
    throw new ConfigError(`the phone's action is ${action}, not call or answer`);
  }
  const target = typeof fields["target"] === "string" && fields["target"] !== "" ? fields["target"] : null;
  if (action === "call" && target === null) {
    throw new ConfigError("a call has no target");
  }
  const registerExpires = seconds(fields, "register_expires", 120);
  if (longestSilenceSeconds(registerExpires) > WEBSOCKET_IDLE_SECONDS - IDLE_MARGIN_SECONDS) {
    throw new ConfigError(
      `a registration of ${registerExpires} s can leave the connection silent for ` +
        `${longestSilenceSeconds(registerExpires)} s, too close to the ${WEBSOCKET_IDLE_SECONDS} s siphon-sip closes it at`,
    );
  }
  const policy = fields["ice_transport_policy"] ?? "all";
  if (policy !== "all" && policy !== "relay") {
    throw new ConfigError(`the phone's ice_transport_policy is ${String(policy)}, not all or relay`);
  }
  const iceServers = fields["ice_servers"] === undefined ? [] : iceServersFrom({ ice_servers: fields["ice_servers"] });
  if (policy === "relay" && iceServers.length === 0) {
    // Relay-only with nothing to relay through can never gather a candidate: say so now, not as a call that
    // times out.
    throw new ConfigError("the phone's ice_transport_policy is relay but it has no ice_servers");
  }
  return {
    server: text(fields, "server"),
    realm: text(fields, "realm"),
    user: text(fields, "user"),
    password: text(fields, "password"),
    action,
    target,
    registerExpires,
    talkSeconds: seconds(fields, "talk_seconds", 6),
    waitSeconds: seconds(fields, "wait_seconds", 40),
    iceServers,
    iceTransportPolicy: policy,
  };
}

/** What `pcConfig` the peer connections of a call are made with. */
export function peerConnectionConfig(config: PhoneConfig): {
  iceServers: IceServerEntry[];
  iceTransportPolicy: IceTransportPolicy;
} {
  return { iceServers: config.iceServers, iceTransportPolicy: config.iceTransportPolicy };
}
