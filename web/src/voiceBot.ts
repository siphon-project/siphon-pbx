// One of an organisation's voice bots, as a form: the pure half, so it can be tested without rendering
// anything.
//
// A bot is a record with a name of its own, which is what a flow's voice block picks it out by on screen;
// the block stores the id, so renaming one changes nothing about a published flow.
//
// The one rule worth restating in the browser rather than only in the server: a caller's voice may cross
// a network in the clear only to a loopback address written out. The server refuses anything else in Rust
// and again in a database constraint, so this is the third copy — and it is here so an administrator is
// told while they are typing rather than after they submit.

import type {
  VoiceBot,
  VoiceBotAudio,
  VoiceBotContext,
  VoiceBotKind,
  VoiceBotMedia,
  VoiceBotSettings,
} from "./api/types";

/**
 * The form for either kind of bot.
 *
 * One object rather than a tagged pair, because the kind is a control on the form and an administrator
 * switching it should not lose what they typed for the other. What the *server* is sent is narrowed by
 * `voiceBotSettings`, which sends only the fields the chosen kind uses — the server refuses the rest, so
 * sending a leftover would be a refusal an administrator could not explain.
 */
export interface VoiceBotForm {
  name: string;
  kind: VoiceBotKind;
  endpoint: string;
  /** Write-only: blank leaves the stored one alone. */
  secret: string;
  /** For a bot this PBX runs. The empty string means none chosen. */
  languageModel: string;
  /** Either one of the organisation's recognisers, or a model the runtime loads itself. */
  speechToText: string;
  localSpeechToText: string;
  /** Either one of the organisation's voices, or a voice the runtime loads itself. */
  voice: string;
  localVoice: string;
  /** How much of each call the bot's brief carries. Sent either way: the same value is no change. */
  context: VoiceBotContext;
  /** Who runs the turns on the bot's call. Sent either way: the same value is no change. */
  media: VoiceBotMedia;
  /** The audio settings the bot changes from that preset (the Advanced tab). Sent either way, as a whole:
   *  the same settings are no change, and `{}` gives every one back to the preset. */
  audio: VoiceBotAudio;
  /** Where the call's brief is sent while the caller is still ringing. Blank is none, and clears a stored
   *  one. For a bot somebody else runs. */
  prepareUrl: string;
  /** The DNS suffix under which the bot may name the instance that takes the media connection. Blank is
   *  none. For a bot somebody else runs. */
  instanceDomain: string;
  /** The networks (CIDRs) inside which the bot may name that instance by IP address, one per line or
   *  separated by commas. Blank is none. For a bot somebody else runs. */
  instanceNetwork: string;
}

/** Whether each of the two swappable roles uses one of the organisation's providers or a local model. */
export type RoleSource = "configured" | "local";

/** Which source a form's recogniser is set to, read off which of the two fields holds something. */
export function recogniserSource(form: VoiceBotForm): RoleSource {
  return form.localSpeechToText.trim() ? "local" : "configured";
}

/** Which source a form's voice is set to. */
export function voiceSource(form: VoiceBotForm): RoleSource {
  return form.localVoice.trim() ? "local" : "configured";
}

/** The shortest secret the server will take. Restated so the browser can say so first. */
export const MIN_SECRET_LENGTH = 16;

/** The longest name the server will take. The same ceiling as every other record an administrator names. */
export const MAX_NAME_LENGTH = 80;

/** A blank form. `kind` says which one it is for, because the two ask for entirely different things. */
export function blankVoiceBotForm(kind: VoiceBotKind = "endpoint"): VoiceBotForm {
  return {
    name: "",
    kind,
    endpoint: "",
    secret: "",
    languageModel: "",
    speechToText: "",
    localSpeechToText: "",
    voice: "",
    localVoice: "",
    context: "none",
    media: "engine_turns",
    audio: {},
    prepareUrl: "",
    instanceDomain: "",
    instanceNetwork: "",
  };
}

/**
 * The form for a bot that exists. The secret is never sent back, so it starts blank.
 *
 * The roles come back as a list of descriptions rather than as identifiers, so the caller passes the bot's
 * own role identifiers separately where it has them; a local role is recoverable from the description,
 * because a local role's `name` *is* the identifier the runtime loads.
 */
export function voiceBotForm(bot: VoiceBot | null, roles: Partial<VoiceBotForm> = {}): VoiceBotForm {
  const local = (which: "speech_to_text" | "text_to_speech") =>
    bot?.roles.find((role) => role.role === which && role.is_local)?.name ?? "";
  return {
    ...blankVoiceBotForm(bot?.kind ?? "endpoint"),
    name: bot?.name ?? "",
    endpoint: bot?.endpoint ?? "",
    localSpeechToText: local("speech_to_text"),
    localVoice: local("text_to_speech"),
    context: bot?.context ?? "none",
    media: bot?.media ?? "engine_turns",
    audio: bot?.audio ?? {},
    prepareUrl: bot?.prepare_url ?? "",
    instanceDomain: bot?.instance_domain ?? "",
    instanceNetwork: (bot?.instance_network ?? []).join("\n"),
    ...roles,
  };
}

/**
 * The reserved value a voice block's `bot` takes to mean the bot the deployment's operator provides,
 * whatever bots the organisation has of its own. Mirrors `OPERATOR_VOICE_BOT` in the flow crate; a bot's own
 * id is a UUID, so it can never collide with this.
 */
export const OPERATOR_VOICE_BOT = "operator";

/** What the picker calls the operator's bot: its name, and who provides it. */
export function operatorBotLabel(provided: string): string {
  return `${provided} (provided by the operator)`;
}

/**
 * What the flow editor's empty bot option says, given how many bots the organisation has.
 *
 * It says what a voice block naming no bot actually does, and that turns on the number of bots rather than
 * on anything in the flow: with one there is a bot to mean, with several there is not and the flow will not
 * publish, with none the block has nothing to hand the caller to at all.
 *
 * Deliberately not worded as a default worth leaving alone. Leaving it unset is a real state a published
 * version can be in — it is how every voice block drawn before a flow could name one reads — but it is a
 * state that stops working the moment a second bot is added, and the option has to say so.
 */
export function noBotNamedLabel(bots: number, provided: string | null = null): string {
  // The operator's bot is the answer only while the organisation has none of its own, as on the server.
  if (bots === 0 && provided !== null) return `Not set — the call goes to ${provided}, provided by the operator`;
  if (bots === 0) return "Not set — there is no bot to go to";
  if (bots === 1) return "Not set — the call goes to the one bot there is";
  return `Not set — will not publish while there are ${bots} bots`;
}

/** The host part of a `ws://` or `wss://` address, or null when it names none. */
export function endpointHost(endpoint: string): string | null {
  const trimmed = endpoint.trim();
  const match = /^wss?:\/\/([^/?#]+)/i.exec(trimmed);
  if (!match?.[1]) return null;
  const authority = match[1];
  if (authority.startsWith("[")) {
    const closed = authority.indexOf("]");
    return closed > 1 ? authority.slice(0, closed + 1) : null;
  }
  const host = authority.split(":")[0] ?? "";
  return host || null;
}

/** Whether `host` is a loopback address written out. A name is not one, however it usually resolves. */
export function isLoopback(host: string): boolean {
  const bare = host.replace(/^\[/, "").replace(/\]$/, "");
  if (bare === "::1" || bare === "0:0:0:0:0:0:0:1") return true;
  const parts = bare.split(".");
  if (parts.length !== 4 || !parts.every((part) => /^\d{1,3}$/.test(part))) return false;
  return parts[0] === "127" && parts.every((part) => Number(part) <= 255);
}

/**
 * Whether a caller's audio reaching this endpoint is protected: TLS, or a loopback address.
 *
 * The same test the server makes, and the reason it is not a warning: an unprotected endpoint is refused,
 * not discouraged.
 */
export function isProtected(endpoint: string): boolean {
  const trimmed = endpoint.trim();
  if (/^wss:\/\//i.test(trimmed)) return true;
  const host = endpointHost(trimmed);
  return host !== null && isLoopback(host);
}

/**
 * Whether `host` is an IP address written out: dotted IPv4, or IPv6 in its brackets. A name is not one.
 *
 * Coarse on purpose: the server parses the address and checks it against the operator's private networks,
 * which the console is not told. This only tells an address apart from a name, which is the one thing the
 * console can say while the administrator types.
 */
export function isAddressWrittenOut(host: string): boolean {
  if (host.startsWith("[") && host.endsWith("]")) return /^[0-9a-f:.]+$/i.test(host.slice(1, -1));
  const parts = host.split(".");
  return parts.length === 4 && parts.every((part) => /^\d{1,3}$/.test(part) && Number(part) <= 255);
}

/** The longest prepare URL the server takes. Matches the column. */
export const MAX_PREPARE_URL_LENGTH = 512;

/** The longest instance domain the server takes: a DNS name's own limit. Matches the column. */
export const MAX_INSTANCE_DOMAIN_LENGTH = 253;

/**
 * What is wrong with a prepare URL as typed, or null. Blank is none and is fine.
 *
 * The coarse half of the rule the server holds in Rust and in a database constraint: `https://` anywhere,
 * plain `http://` only to a loopback address or an IP address written out (the server checks that one against
 * the private networks the operator named, which the console is not told), no credentials, no query string,
 * no fragment. Whether a bot with no secret may be posted to a public address is the server's to say.
 */
export function prepareUrlProblem(text: string): string | null {
  const url = text.trim();
  if (!url) return null;
  if ([...url].length > MAX_PREPARE_URL_LENGTH) {
    return `A prepare URL may have at most ${MAX_PREPARE_URL_LENGTH} characters.`;
  }
  const match = /^(https?):\/\/([^/?#]*)/i.exec(url);
  if (!match) return "The prepare URL must begin https://, such as https://bot.example.com/prepare.";
  const authority = match[2] ?? "";
  if (!authority) return "The prepare URL names no host.";
  if (authority.includes("@")) return "The prepare URL carries no user name or password; the secret is a setting of its own.";
  if (/\s/.test(url)) return "The prepare URL must have no spaces in it.";
  if (url.includes("?") || url.includes("#")) return "Leave off any query string or fragment.";
  if (match[1]?.toLowerCase() === "http") {
    const host = authority.startsWith("[") ? authority.slice(0, authority.indexOf("]") + 1) : (authority.split(":")[0] ?? "");
    if (!isLoopback(host) && !isAddressWrittenOut(host)) {
      return "Plain http:// is only for this machine or an IP address on a private network. Use https://.";
    }
  }
  return null;
}

/**
 * What is wrong with an instance domain as typed, or null. Blank is none and is fine.
 *
 * A bare DNS name of at least two labels, such as bots.example.com: no scheme, port or wildcard (every
 * subdomain is covered already), and not an IP address. Upper case is folded by the server.
 */
export function instanceDomainProblem(text: string): string | null {
  const domain = text.trim();
  if (!domain) return null;
  if (domain.length > MAX_INSTANCE_DOMAIN_LENGTH) {
    return `An instance domain may have at most ${MAX_INSTANCE_DOMAIN_LENGTH} characters.`;
  }
  if (domain.includes("*")) {
    return "No wildcard: the domain and every subdomain under it are covered already.";
  }
  if (domain.includes("://") || domain.includes(":") || domain.includes("/")) {
    return "Give a bare name such as bots.example.com, with no scheme, port or path.";
  }
  const labels = domain.toLowerCase().split(".");
  if (labels.length < 2 || !labels.every((label) => /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/.test(label))) {
    return "An instance domain is a DNS name of at least two labels, such as bots.example.com.";
  }
  if (/^\d+$/.test(labels[labels.length - 1] ?? "")) return "An instance domain is a name, not an IP address.";
  return null;
}

/** The most networks an instance network lists. Matches the server and the column. */
export const MAX_INSTANCE_NETWORK = 8;

/** The networks written in an instance network field: split on commas and whitespace, blanks dropped. */
export function instanceNetworkList(text: string): string[] {
  return text.split(/[\s,]+/).filter((entry) => entry !== "");
}

/**
 * What is wrong with an instance network as typed, or null. Blank is none and is fine.
 *
 * Only the shape is checked here: one to eight networks, each an IPv4 or IPv6 address with an optional
 * prefix. That each lies inside a private network the deployment names is the server's to say, since the
 * console is not told which they are.
 */
export function instanceNetworkProblem(text: string): string | null {
  const networks = instanceNetworkList(text);
  if (networks.length > MAX_INSTANCE_NETWORK) {
    return `An instance network lists at most ${MAX_INSTANCE_NETWORK} networks.`;
  }
  for (const network of networks) {
    const [address, prefix, ...rest] = network.split("/");
    const ipv4 = /^(\d{1,3})(\.\d{1,3}){3}$/.test(address ?? "");
    const ipv6 = /^[0-9a-fA-F:.]+$/.test(address ?? "") && (address ?? "").includes(":");
    const prefixShaped = prefix === undefined || /^\d{1,3}$/.test(prefix);
    if (rest.length > 0 || !(ipv4 || ipv6) || !prefixShaped) {
      return `${network} is not a network: give one such as 10.0.0.0/24 or fd00::/64.`;
    }
  }
  return null;
}

/** The longest identifier of a model the runtime loads itself. Matches the server and the column. */
export const MAX_LOCAL_MODEL_LENGTH = 128;

/**
 * What is wrong with the form, in the order an administrator would fix it. Empty when it may be saved.
 *
 * `plainWsOnPrivateNetworks` is whether the operator named private networks a bot may be reached on over
 * plain ws:// (`VoiceRuntimeHosting.plain_ws_on_private_networks`). Then a ws:// address written out is left
 * for the server to check against those networks, and only a name is refused here.
 */
export function voiceBotProblems(
  form: VoiceBotForm,
  hasStoredSecret: boolean,
  plainWsOnPrivateNetworks = false,
): string[] {
  const problems: string[] = [];
  const name = form.name.trim();
  if (!name) {
    problems.push("Give the bot a name, so a flow's voice block can tell it from the others.");
  } else if ([...name].length > MAX_NAME_LENGTH) {
    // Counted in code points, the way the server counts it (`chars().count()`), not in UTF-16 units: a
    // name of emoji or of anything outside the basic plane would otherwise be refused here at half the
    // length the server takes.
    problems.push(`A name may have at most ${MAX_NAME_LENGTH} characters.`);
  }
  if (form.kind === "hosted") return problems.concat(hostedProblems(form));
  const endpoint = form.endpoint.trim();
  if (!endpoint) {
    problems.push("Give the address the media engine should dial, such as wss://bot.example.com/stream.");
    return problems;
  }
  if (!/^wss?:\/\//i.test(endpoint)) {
    problems.push("The address must begin ws:// or wss://.");
  } else if (endpointHost(endpoint) === null) {
    problems.push("The address names no host.");
  } else if (!isProtected(endpoint)) {
    const host = endpointHost(endpoint) ?? "";
    if (!plainWsOnPrivateNetworks) {
      problems.push(
        "That is plain ws:// to a host that is not loopback, so every caller's voice would cross the network in clear text. Use wss://, or run the bot on this machine and reach it over loopback.",
      );
    } else if (!isAddressWrittenOut(host)) {
      problems.push(
        "Plain ws:// to a private network takes an IP address written out, not a name: what a name resolves to can change after it is checked. Use wss://, or the bot's address on this deployment's private network.",
      );
    }
  }
  if (endpoint.includes("?") || endpoint.includes("#")) {
    problems.push("Leave off any query string: the call's own parameters are added to it.");
  }
  if (endpoint.includes("{") || endpoint.includes("}")) {
    problems.push("Braces are placeholders to the media engine, and one it does not know fails the call.");
  }
  if (endpoint.includes("@")) {
    problems.push("The address carries no user name or password; the secret is a setting of its own.");
  }
  const secret = form.secret.trim();
  if (secret && secret.length < MIN_SECRET_LENGTH) {
    problems.push(`A secret needs at least ${MIN_SECRET_LENGTH} characters.`);
  }
  if (secret && /\s/.test(form.secret.trim())) {
    problems.push("A secret cannot hold spaces; check what was pasted.");
  }
  const prepare = prepareUrlProblem(form.prepareUrl);
  if (prepare) problems.push(prepare);
  const domain = instanceDomainProblem(form.instanceDomain);
  if (domain) problems.push(domain);
  const network = instanceNetworkProblem(form.instanceNetwork);
  if (network) problems.push(network);
  if (!secret && !hasStoredSecret) {
    problems.push("Give the secret the bot will present when it reports, so a stranger's report is refused.");
  }
  return problems;
}

/**
 * What is wrong with a bot this PBX runs.
 *
 * Every rule here is one the server enforces too; this is so an administrator is told while they are
 * choosing rather than after they submit. The "exactly one" rules are the ones worth stating: a bot with
 * both a configured recogniser and a local one would be a call whose audio went somewhere that depended on
 * which line of code read the row first, so the server refuses it and the form cannot produce it.
 */
function hostedProblems(form: VoiceBotForm): string[] {
  const problems: string[] = [];
  if (!form.languageModel.trim()) {
    problems.push(
      "Choose the language model that decides what the bot says. Set one up under AI providers first if there is none.",
    );
  }
  const localRecogniser = form.localSpeechToText.trim();
  if (recogniserSource(form) === "local") {
    problems.push(...localModelProblems(localRecogniser, "recogniser"));
  } else if (!form.speechToText.trim()) {
    problems.push("Choose what hears the caller: one of this organisation's recognisers, or a local model.");
  }
  const localVoice = form.localVoice.trim();
  if (voiceSource(form) === "local") {
    problems.push(...localModelProblems(localVoice, "voice"));
  } else if (!form.voice.trim()) {
    problems.push("Choose the voice the bot speaks with: one of this organisation's, or a local one.");
  }
  return problems;
}

/** What is wrong with the identifier a local model is loaded with. */
function localModelProblems(identifier: string, what: string): string[] {
  if (!identifier) return [`Name the ${what} the runtime should load.`];
  if ([...identifier].length > MAX_LOCAL_MODEL_LENGTH) {
    return [`A model identifier may have at most ${MAX_LOCAL_MODEL_LENGTH} characters.`];
  }
  if (/\s/.test(identifier)) {
    return [`A ${what} identifier holds no spaces; check what was pasted.`];
  }
  return [];
}

/**
 * The form as the API takes it, narrowed to the chosen kind.
 *
 * **Only the fields the kind uses are sent**, and that is not tidiness: the server refuses an endpoint bot
 * that names a model and a hosted bot that names an address, so a leftover from switching the kind on the
 * form would come back as a refusal an administrator had no way to explain.
 *
 * A blank secret is sent as none, which keeps the stored one.
 */
export function voiceBotSettings(form: VoiceBotForm): VoiceBotSettings {
  const name = form.name.trim();
  if (form.kind === "hosted") {
    const local = recogniserSource(form) === "local";
    const localSpeaking = voiceSource(form) === "local";
    return {
      name,
      kind: "hosted",
      endpoint: null,
      secret: null,
      language_model: form.languageModel.trim() || null,
      speech_to_text: local ? null : form.speechToText.trim() || null,
      local_speech_to_text: local ? form.localSpeechToText.trim() : null,
      voice: localSpeaking ? null : form.voice.trim() || null,
      local_voice: localSpeaking ? form.localVoice.trim() : null,
      context: form.context,
      media: form.media,
      audio: form.audio,
    };
  }
  const secret = form.secret.trim();
  return {
    name,
    kind: "endpoint",
    endpoint: form.endpoint.trim(),
    secret: secret ? secret : null,
    language_model: null,
    speech_to_text: null,
    local_speech_to_text: null,
    voice: null,
    local_voice: null,
    context: form.context,
    media: form.media,
    audio: form.audio,
    // Sent either way: a blank clears a stored one and the same value is no change.
    prepare_url: form.prepareUrl.trim(),
    instance_domain: form.instanceDomain.trim(),
    // Sent either way: an empty list clears a stored one and the same list is no change.
    instance_network: instanceNetworkList(form.instanceNetwork),
  };
}
