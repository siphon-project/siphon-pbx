// The flow document as the API exchanges it: the same shape as the Rust model in
// crates/siphon-pbx-flow/src/model.rs. Port rules are checked against the Rust side by
// ports.fixture.json, which a Rust test writes and model.test.ts reads.

export interface Position {
  x: number;
  y: number;
}

export type ValueSource = { from: "static"; value: string } | { from: "variable"; name: string };

export type Matcher =
  | { kind: "equals"; value: string }
  | { kind: "starts_with"; prefix: string }
  | { kind: "one_of"; values: string[] };

export interface MatchCase {
  port: string;
  matcher: Matcher;
}

export interface IvrOption {
  port: string;
  digits: string;
}

/**
 * One thing a caller may ask a spoken menu for, with an output port of its own.
 *
 * The port is both what the canvas wires and the word the bot reports to choose it; the description is
 * what the option covers, which is what lets a model tell two of them apart.
 */
export interface SpokenOption {
  port: string;
  description: string;
}

export type RingStrategy = "all" | "sequential";

/**
 * Whose ringing call a Pick up block takes.
 *
 * `any_extension` is group pickup: whatever is ringing, longest-ringing first. `extension` is directed
 * pickup, which takes that extension's call and nobody else's.
 */
export type PickUpFrom = { kind: "any_extension" } | { kind: "extension"; extension: string };

/**
 * What a Set call handling block changes, always on the extension that placed the call.
 *
 * A forward's target is written as it is dialled: an extension number, or a number outside as the phone
 * dials it, which the PBX reads against the organisation's dialling plan when it is stored. An
 * emergency number is refused there.
 */
export type CallHandlingChange =
  | { kind: "do_not_disturb"; state: "on" | "off" | "flip" }
  | { kind: "forward"; when: "always" | "busy" | "no_answer"; target: string }
  | { kind: "cancel_forward"; when: "always" | "busy" | "no_answer" | "all" };

/** The form a number goes out in, which is the carrier's choice rather than the caller's. */
export type NumberForm =
  | { form: "e164" }
  | { form: "national_dialling" }
  | { form: "as_dialled" }
  | { form: "digits"; strip_prefix: string; prepend: string };

/** What the far end is told an outbound call is from. */
export type CallerId =
  | { from: "trunk" }
  | { from: "fixed"; number: string }
  | { from: "caller" }
  | { from: "withheld" }
  // A dial out's alone: the number of ours the caller dialled, when it is assigned to the trunk the call leaves
  // through, and the trunk's own number otherwise. Set bare; the call decides the rest.
  | { from: "called_number" };

export const NUMBER_FORM_LABELS: Record<NumberForm["form"], string> = {
  e164: "International (+31…)",
  national_dialling: "As dialled at home (0…)",
  as_dialled: "Exactly as the caller dialled",
  digits: "Strip and prepend digits",
};

export const CALLER_ID_LABELS: Record<CallerId["from"], string> = {
  trunk: "The trunk's own number",
  fixed: "A number of ours",
  caller: "Whoever is calling",
  withheld: "Withheld",
  called_number: "The number that was dialled, on its own trunk",
};

/** The caller IDs a divert offers: it has no inbound trunk to read the dialled number against. */
export const DIVERT_CALLER_IDS: CallerId["from"][] = ["trunk", "fixed", "caller", "withheld"];

/** Where a divert sends the call. */
export type DivertTarget =
  | { to: "extension"; extension: string }
  | { to: "number"; number: string; trunks: string[]; send_as: NumberForm; caller_id: CallerId };

/** Why a call is being diverted, which the far end reads to decide what to do with it. */
export type DivertReason = "unconditional" | "user_busy" | "no_answer" | "unavailable";

/** Every reason, in the order the editor lists them. */
export const DIVERT_REASONS: DivertReason[] = ["unconditional", "user_busy", "no_answer", "unavailable"];

/** What the editor calls a reason, and what the far end is told it means. */
export const DIVERT_REASON_LABELS: Record<DivertReason, string> = {
  unconditional: "Always",
  user_busy: "They are on another call",
  no_answer: "Nobody answered",
  unavailable: "They cannot be reached",
};

/**
 * Which mailbox a voicemail block records into: a mailbox chosen here by its id, or the mailbox of
 * whoever the call was ringing, resolved while the call runs.
 */
export type MailboxTarget = string | { of: MailboxOwner };

/** Whose own mailbox a message goes in. */
export type MailboxOwner = "ringing_extension";

/** The mailbox of whoever was ringing, as the block writes it. */
export const RINGING_EXTENSION: MailboxTarget = { of: "ringing_extension" };

/** Whether the target is somebody's own mailbox rather than one named here. */
export function isOwnMailbox(target: MailboxTarget): target is { of: MailboxOwner } {
  return typeof target !== "string";
}

/** What the editor calls each owner. */
export const MAILBOX_OWNER_LABELS: Record<MailboxOwner, string> = {
  ringing_extension: "The extension that was ringing",
};

/** Why a call is refused. Each is answered with the final response that says so. */
export type RejectCause = "busy" | "not_allowed" | "unknown_number";

/** Every cause, in the order the editor lists them. */
export const REJECT_CAUSES: RejectCause[] = ["busy", "not_allowed", "unknown_number"];

/** What the editor calls a cause. */
export const REJECT_CAUSE_LABELS: Record<RejectCause, string> = {
  busy: "Busy",
  not_allowed: "Not allowed",
  unknown_number: "Unknown number",
};

/** A block of consecutive numbers a flow claims, both ends included. */
export interface NumberRange {
  from: string;
  to: string;
}

/** How a voice block spreads its calls over several bots. */
export type PoolRule = "percentage" | "load";

/** One bot of a pool. `weight` is its share under `percentage`, relative to the other weights (they need not
 *  add up to 100); `max_concurrent` skips the bot while it holds that many calls, across every flow. */
export interface PoolMember {
  bot: string;
  weight: number;
  max_concurrent?: number;
}

/** Two to ten bots and a rule. Replaces the block's single `bot`; the two are never both set. */
export interface BotPool {
  rule: PoolRule;
  members: PoolMember[];
}

/** Whose audio a Listen block streams. */
export type ListenDirection = "caller" | "callee" | "both";

/** How a Listen block lays the audio out: one party per channel, or everything mixed. */
export type ListenChannels = "stereo" | "mono";

/** The wire rates a Listen block offers, in hertz. The engine takes any multiple of 1000 from 8000 to 48000. */
export const LISTEN_SAMPLE_RATES = [8000, 16000, 24000, 32000, 48000];

export type Block =
  | { type: "inbound"; numbers: string[]; ranges: NumberRange[]; catch_all: boolean }
  | { type: "outbound" }
  | { type: "destination" }
  | { type: "time_schedule"; schedule: string }
  | { type: "override"; toggle: string }
  | { type: "set_override"; toggle: string; state: "on" | "off" | "flip" }
  | { type: "set_call_handling"; change: CallHandlingChange }
  | { type: "set_variable"; name: string; value: ValueSource }
  | { type: "match_variable"; name: string; cases: MatchCase[] }
  | { type: "extension_status"; extensions: string[]; threshold_percent: number }
  | { type: "divert"; target: DivertTarget; reason: DivertReason; ring_secs: number }
  | { type: "announcement"; prompt: string }
  | { type: "remote_announcement"; endpoint: string }
  | { type: "go_to_flow"; flow: string }
  | {
      type: "ivr_menu";
      prompt: string;
      attempts: number;
      response_timeout_ms: number;
      digit_timeout_ms: number;
      invalid_prompt: string | null;
      options: IvrOption[];
    }
  // `bot` is the id of one of the organisation's bots, or the reserved value `operator` for the bot the
  // deployment's operator provides, and null is a version that does not say which.
  // It is always written out, never left off: that is what tells a block saying "none" from one written
  // before a flow could say. Null goes to the organisation's bot while it has exactly one, and to none
  // once it has several, which the validator refuses at publish and the executor sends out `unavailable`.
  // `destinations` narrows the bot to some of the organisation's transfer destinations, by name; absent is every
  // one of them.
  // `pool` names several bots and a rule in place of `bot` (which is then null): see `BotPool`. Absent for a
  // block naming one bot, and left off the wire then, so a block drawn before pools is unchanged.
  | {
      type: "voice_bot";
      bot: string | null;
      pool?: BotPool;
      instructions: string;
      max_secs: number;
      destinations?: string[];
    }
  // Tells a bot about the call while it still rings, and leaves by `ready` once the bot says it is. `bot`
  // resolves as a voice block's does. Does not answer the call.
  | { type: "prepare_voice_bot"; bot: string | null; pool?: BotPool; max_wait_secs: number }
  | {
      type: "voice_menu";
      bot: string | null;
      pool?: BotPool;
      instructions: string;
      options: SpokenOption[];
      max_secs: number;
      destinations?: string[];
    }
  // A pickup's target is two policies rather than an optional extension: one takes a named extension's
  // call and refuses anybody else's, the other takes whatever is ringing.
  | { type: "pick_up"; from: PickUpFrom }
  | { type: "ring_extension"; extension: string; timeout_secs: number }
  | { type: "ring_group"; extensions: string[]; strategy: RingStrategy; timeout_secs: number }
  | { type: "queue"; queue: string; breakout_key: string | null }
  // `every_outbound_trunk` takes the organisation's outbound trunks as the call finds them, and then
  // `trunks` is empty: the block names no trunk, so a trunk can be replaced without editing the flow.
  | {
      type: "dial_out";
      trunks: string[];
      every_outbound_trunk?: boolean;
      // Set: the trunk the call came in on is tried first, when it carries calls out (and, where `trunks` is
      // listed, is listed); a call with no inbound trunk keeps the order.
      inbound_trunk_first?: boolean;
      // Set: the call goes to a WhatsApp user from this business number, through no trunk.
      whatsapp?: { business_number: string };
      // Set: the number a voice bot gave a Prepare bot block, instead of the one that was dialled.
      to?: DialTo;
      number: NumberForm;
      caller_id: CallerId;
      ring_secs: number;
    }
  | { type: "transcribe"; summarise: boolean }
  // `bot` is one of the organisation's voice bots (or the reserved `operator`), null for the only one it has.
  | {
      type: "listen";
      bot: string | null;
      direction: ListenDirection;
      channels: ListenChannels;
      sample_rate: number;
    }
  | { type: "translate"; caller_language: string; callee_language: CalleeLanguage }
  | { type: "record_call"; announcement: string | null; max_secs: number }
  | { type: "voicemail"; mailbox: MailboxTarget }
  | { type: "reject"; cause: RejectCause }
  | { type: "hang_up" };

/** Whom a Dial out calls, when it is not the number that was dialled. */
export type DialTo = { from: "variable"; name: string };

/** The variable that holds the number a voice bot gave a Prepare bot block. */
export const PREPARED_NUMBER = "prepared.number";

/**
 * Which language the party who answers speaks: whoever answers the ring, from their own spoken language
 * (the fallback when they have none), or one fixed language. Two policies, so a tagged union and not an
 * optional field.
 */
export type CalleeLanguage = { kind: "answering_user"; fallback: string } | { kind: "fixed"; language: string };

export type BlockType = Block["type"];

export interface FlowNode {
  id: string;
  position: Position;
  label?: string;
  block: Block;
}

export interface Edge {
  from: string;
  port: string;
  to: string;
}

export interface Flow {
  name: string;
  nodes: FlowNode[];
  edges: Edge[];
}

/** The block's output ports, in the order the editor draws them. */
export function ports(block: Block): string[] {
  switch (block.type) {
    case "inbound":
    case "outbound":
    case "set_variable":
    case "announcement":
      return ["next"];
    case "remote_announcement":
      return ["next", "unavailable"];
    case "go_to_flow":
      return ["unavailable"];
    case "destination":
      return ["emergency", "internal", "national", "international", "premium", "other"];
    case "time_schedule":
      return ["inside", "outside", "holiday"];
    case "override":
      return ["normal", "override"];
    case "set_override":
    case "set_call_handling":
      return ["next", "failed"];
    case "match_variable":
      return [...block.cases.map((entry) => entry.port), "no_match"];
    case "extension_status":
      return ["all_available", "some_available", "none_available"];
    case "ivr_menu":
      return [...block.options.map((option) => option.port), "no_input", "invalid"];
    // `queue_failover` is optional on the server, as `ready_record` is: a bot that put the caller in a queue
    // whose wait ran out takes `unavailable` when it has no cable.
    case "voice_bot":
      return ["completed", "unavailable", "transferred", "queue_failover"];
    // `ready_record` is optional on the server: a bot that asks for a recording takes `ready` when it has no
    // cable, so a flow drawn before the port existed still publishes. So are `dial` and `dial_record`: a bot
    // that gives a number the flow has no cable for is refused it and still has the call.
    case "prepare_voice_bot":
      return ["ready", "ready_record", "dial", "dial_record", "unavailable"];
    // The declared options and nothing else. What makes this a menu rather than a conversation is that a
    // call can only leave it by a port drawn here: the PBX checks what the bot reports against this list
    // and sends anything else out of no_match.
    case "voice_menu":
      return [...block.options.map((option) => option.port), "no_match", "unavailable", "transferred", "queue_failover"];
    // No port for having taken the call, as a ring has none for being answered: the two parties are
    // talking and there is nothing left for the flow to decide.
    case "pick_up":
      return ["nothing_ringing", "failed"];
    case "ring_extension":
    case "ring_group":
    case "divert":
      return ["no_answer", "busy", "unavailable"];
    case "dial_out":
      return ["no_answer", "busy", "rejected", "no_route"];
    case "queue":
      return block.breakout_key ? ["failover", "breakout"] : ["failover"];
    case "transcribe":
    case "listen":
    case "translate":
    case "record_call":
      return ["next", "failed"];
    case "voicemail":
    case "reject":
    case "hang_up":
      return [];
  }
}

/**
 * What a flow or one of its published versions claims, in the order a call is matched against it: the
 * numbers it names, the blocks of consecutive numbers it takes, and every other number of the
 * organisation. Written out for reading, so a flow that claims only a block or only the rest does not read
 * as claiming nothing.
 */
export function claimed(claims: { numbers: string[]; ranges: NumberRange[]; catch_all: boolean }): string[] {
  return [
    ...claims.numbers,
    ...claims.ranges.map((range) => `${range.from}-${range.to}`),
    ...(claims.catch_all ? ["any other number"] : []),
  ];
}

/**
 * The numbers a call could have been dialled to and reached this entry block: the ones it names, and the
 * first number of each block it claims. A flow that only takes every other number of the organisation
 * names none of them, so a simulation against that one has to say what was dialled.
 */
export function dialledNumbers(block: Extract<Block, { type: "inbound" }>): string[] {
  return [...block.numbers, ...block.ranges.map((range) => range.from).filter(Boolean)];
}

/** Whether cables may plug into the block. The entry block is where calls start; nothing leads to it. */
export function hasInput(block: Block): boolean {
  return block.type !== "inbound" && block.type !== "outbound";
}

const PORT_LABELS: Record<string, string> = {
  inside: "inside hours",
  outside: "outside hours",
  no_match: "no match",
  all_available: "all available",
  some_available: "some available",
  none_available: "none available",
  no_input: "no input",
  no_answer: "no answer",
  // Both steps that attach something to the call's audio leave by `failed`, and they want different
  // words for it. The default here is the transcript's; `portLabel` says the recording's.
  failed: "not transcribed",
};

/** What a port is called on the canvas. */
export function portLabel(block: Block, port: string): string {
  if (block.type === "ivr_menu") {
    const option = block.options.find((candidate) => candidate.port === port);
    if (option) return `${option.digits} · ${port.replaceAll("_", " ")}`;
  }
  if (block.type === "queue" && port === "breakout" && block.breakout_key) {
    return `breakout · ${block.breakout_key}`;
  }
  if (block.type === "record_call" && port === "failed") return "not recorded";
  if (block.type === "translate" && port === "failed") return "not translated";
  if (block.type === "listen" && port === "failed") return "not listened to";
  return PORT_LABELS[port] ?? port.replaceAll("_", " ");
}

/** The names the flow's set variable blocks set: each once, sorted, blocks without a name left out. */
export function variablesIn(flow: Flow): string[] {
  const names = new Set<string>();
  for (const node of flow.nodes) {
    if (node.block.type === "set_variable" && node.block.name.trim() !== "") names.add(node.block.name);
  }
  return [...names].sort();
}

/** A port id from a name someone typed: lower case, words joined by underscores. */
export function portId(name: string): string {
  return name
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "_")
    .replace(/^_+|_+$/g, "");
}

/**
 * A port id for a case or an option being added: `case_1`, `case_2`, ..., skipping every port the
 * block already has, the fallback ports included.
 *
 * Numbering from how many there are would hand a new case the name of one that is still there:
 * remove the first of two cases and add another, and both are `case_2`. Two outputs of one name is
 * a block whose second case can never be wired anywhere of its own, and whose calls leave by the
 * first case's cable.
 */
export function freePortId(block: Block, base: string): string {
  const taken = new Set(ports(block));
  for (let index = 1; ; index += 1) {
    const candidate = `${base}_${index}`;
    if (!taken.has(candidate)) return candidate;
  }
}

/** The keys a menu offers, in the order a new option is given the first one that is free. */
const MENU_KEYS = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0", "*", "#"];

/**
 * The keys for an option being added: the first single key no option of the menu answers to already,
 * and that none of them begins with either, since a caller pressing it could be starting a longer
 * sequence. Counting the options would repeat a key for the same reason it would repeat a port.
 *
 * With every key taken there is none left to offer, so the option comes up with no keys for someone
 * to fill in, and the validator says so until they do.
 */
export function freeDigits(options: readonly IvrOption[]): string {
  const taken = options.map((option) => option.digits).filter((digits) => digits !== "");
  return MENU_KEYS.find((key) => !taken.some((digits) => digits.startsWith(key))) ?? "";
}

/** An id for a new node of `type`, unused in `flow`: `menu`, `menu-2`, ... */
export function newNodeId(flow: Flow, type: BlockType): string {
  const base = type.replaceAll("_", "-");
  const taken = new Set(flow.nodes.map((node) => node.id));
  if (!taken.has(base)) return base;
  for (let index = 2; ; index += 1) {
    const candidate = `${base}-${index}`;
    if (!taken.has(candidate)) return candidate;
  }
}
