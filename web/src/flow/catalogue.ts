// What the editor knows about each kind of block: its family (and tint), icon, name, and the block
// a new node starts as. Only blocks the engine runs are listed; nothing here is a placeholder. Also
// the variables every call starts with. Both are held to the Rust catalogue by catalogue.fixture.json.

import type { IconName } from "../components/Icon";
import type { Block, BlockType } from "./model";

export type Family = "start" | "route" | "prompt" | "people" | "message" | "voice_ai" | "end";

export interface BlockInfo {
  type: BlockType;
  name: string;
  family: Family;
  icon: IconName;
  description: string;
}

export const FAMILY_NAMES: Record<Family, string> = {
  start: "Start",
  route: "Routing",
  prompt: "Prompts",
  people: "People",
  message: "Messages",
  voice_ai: "Voice AI",
  end: "End",
};

export const CATALOGUE: BlockInfo[] = [
  { type: "inbound", name: "Inbound number", family: "start", icon: "inbound", description: "Where calls to your numbers start." },
  { type: "outbound", name: "Outbound call", family: "start", icon: "outbound", description: "Where calls your people place start." },
  { type: "destination", name: "Destination", family: "route", icon: "destination", description: "Branch on where the dialled number goes." },
  { type: "time_schedule", name: "Time schedule", family: "route", icon: "clock", description: "Inside hours, outside hours or a holiday." },
  { type: "override", name: "Override", family: "route", icon: "toggle", description: "A switch you flip, such as night service." },
  { type: "set_override", name: "Set override", family: "route", icon: "toggle", description: "Flip a switch, such as putting the office into night service." },
  { type: "set_variable", name: "Set variable", family: "route", icon: "braces", description: "Remember a value for later in the call." },
  { type: "match_variable", name: "Match variable", family: "route", icon: "branch", description: "Branch on a variable, such as the caller's number." },
  { type: "extension_status", name: "Extension status", family: "route", icon: "pulse", description: "Branch on how many people are free." },
  { type: "divert", name: "Divert", family: "route", icon: "divert", description: "Forward the call to an extension or a number outside." },
  { type: "go_to_flow", name: "Go to flow", family: "route", icon: "flows", description: "Hand the call to another flow, which carries on from its entry." },
  { type: "announcement", name: "Announcement", family: "prompt", icon: "speaker", description: "Play a prompt, then carry on." },
  { type: "remote_announcement", name: "Remote announcement", family: "prompt", icon: "speaker", description: "Play audio fetched from an announcement endpoint, then carry on." },
  { type: "ivr_menu", name: "IVR menu", family: "prompt", icon: "keypad", description: "Play a menu and branch on the key pressed." },
  { type: "pick_up", name: "Pick up", family: "people", icon: "phone", description: "Take over a call ringing somewhere else." },
  { type: "set_call_handling", name: "Set call handling", family: "people", icon: "phone", description: "Switch do not disturb or call forwarding for the extension that is calling." },
  { type: "ring_extension", name: "Ring extension", family: "people", icon: "phone", description: "Ring one person." },
  { type: "ring_group", name: "Ring group", family: "people", icon: "people", description: "Ring several people, together or in turn." },
  { type: "queue", name: "Queue", family: "people", icon: "queue", description: "Wait in line for the next free agent." },
  { type: "dial_out", name: "Dial out", family: "people", icon: "outbound", description: "Place the call out through a trunk, or to a WhatsApp user." },
  { type: "voicemail", name: "Voicemail", family: "message", icon: "voicemail", description: "Let the caller leave a message." },
  { type: "record_call", name: "Record", family: "message", icon: "record", description: "Record the call, and tell the parties first if you like." },
  { type: "transcribe", name: "Transcribe", family: "voice_ai", icon: "transcript", description: "Transcribe the call, and optionally summarise it." },
  { type: "listen", name: "Listen", family: "voice_ai", icon: "listen", description: "Stream a live copy of the call's audio to the organisation's own listener, which can bring a voice bot into the call." },
  { type: "translate", name: "Translate", family: "voice_ai", icon: "translate", description: "Translate the call between the caller and whoever answers." },
  { type: "prepare_voice_bot", name: "Prepare bot", family: "voice_ai", icon: "prepare_bot", description: "Ring the caller while a voice bot gets ready, then carry on." },
  { type: "voice_bot", name: "Voice bot", family: "voice_ai", icon: "bot", description: "Let the caller talk to a voice bot." },
  {
    type: "voice_menu",
    name: "Spoken menu",
    family: "voice_ai",
    icon: "speech",
    description: "Ask what the caller wants in words, and route on one of the options you list.",
  },
  { type: "reject", name: "Reject", family: "end", icon: "reject", description: "Refuse the call and say why." },
  { type: "hang_up", name: "Hang up", family: "end", icon: "hangup", description: "End the call." },
];

/** A variable every call starts with. A flow reads it, but cannot set it. */
export interface CallVariable {
  name: string;
  description: string;
}

export const CALL_VARIABLES: CallVariable[] = [
  {
    name: "caller.number",
    description: "The caller's number in E.164 (+ and the country code) where it reads as one, otherwise as delivered.",
  },
  { name: "caller.delivered", description: "The caller's number exactly as the call delivered it." },
  {
    name: "caller.national",
    description: "The caller's number in national form, for a caller in the organisation's own country.",
  },
  { name: "caller.name", description: "The caller's display name, if they sent one." },
  { name: "dialled.number", description: "The number the caller dialled." },
  { name: "dialled.destination", description: "Where the dialled number goes, once a Destination block has read it." },
  { name: "dialled.e164", description: "The dialled number in E.164, once a Destination block has read it." },
  {
    name: "prepared.number",
    description: "The number a voice bot gave a Prepare bot block to dial, instead of taking the call.",
  },
];

export function blockInfo(type: BlockType): BlockInfo {
  const info = CATALOGUE.find((entry) => entry.type === type);
  if (!info) throw new Error(`unknown block type ${type}`);
  return info;
}

/** What a new block of `type` starts as, naming the first matching thing that exists. */
export function newBlock(
  type: BlockType,
  first: { schedule?: string; toggle?: string; prompt?: string; extension?: string; queue?: string; mailbox?: string; trunk?: string },
): Block {
  switch (type) {
    case "inbound":
      // No claim at all to start with, the same as before blocks existed: the validator then asks for one,
      // and a catch-all is never switched on for somebody.
      return { type, numbers: [], ranges: [], catch_all: false };
    case "outbound":
    case "destination":
      return { type };
    case "time_schedule":
      return { type, schedule: first.schedule ?? "" };
    case "override":
      return { type, toggle: first.toggle ?? "" };
    case "set_override":
      return { type, toggle: first.toggle ?? "", state: "on" };
    // The least surprising of the three to start with: it only silences the phone that placed the call.
    case "set_call_handling":
      return { type, change: { kind: "do_not_disturb", state: "on" } };
    case "set_variable":
      return { type, name: "", value: { from: "static", value: "" } };
    case "match_variable":
      return { type, name: "caller.number", cases: [] };
    case "extension_status":
      return { type, extensions: first.extension ? [first.extension] : [], threshold_percent: 50 };
    case "divert":
      return {
        type,
        target: { to: "extension", extension: first.extension ?? "" },
        reason: "no_answer",
        ring_secs: 25,
      };
    case "announcement":
      return { type, prompt: first.prompt ?? "" };
    case "remote_announcement":
      return { type, endpoint: "" };
    case "go_to_flow":
      return { type, flow: "" };
    case "ivr_menu":
      return {
        type,
        prompt: first.prompt ?? "",
        attempts: 3,
        response_timeout_ms: 5000,
        digit_timeout_ms: 3000,
        invalid_prompt: null,
        options: [{ port: "option_1", digits: "1" }],
      };
    // The wider of the two to start with, deliberately: a new block that named the first extension in
    // the directory would be aimed at somebody nobody chose.
    case "pick_up":
      return { type, from: { kind: "any_extension" } };
    case "ring_extension":
      return { type, extension: first.extension ?? "", timeout_secs: 20 };
    case "ring_group":
      return { type, extensions: first.extension ? [first.extension] : [], strategy: "all", timeout_secs: 20 };
    case "queue":
      return { type, queue: first.queue ?? "", breakout_key: null };
    case "dial_out":
      return {
        type,
        trunks: first.trunk ? [first.trunk] : [],
        number: { form: "e164" },
        caller_id: { from: "trunk" },
        ring_secs: 30,
      };
    case "transcribe":
      // A summary is off to begin with: it sends the transcript to a second provider, which is a
      // separate thing to have agreed to, so it is never on by default.
      return { type, summarise: false };
    case "listen":
      // No bot named, for the reason a voice block names none. Both parties, one on each channel, at 16 kHz:
      // what a listener built on the usual speech toolkits expects, and the one shape that needs no thought.
      return { type, bot: null, direction: "both", channels: "stereo", sample_rate: 16000 };
    case "translate":
      // Both sides start in the same language, so a block that has not been set up translates nothing
      // and says so on the canvas rather than guessing a language pair for the operator.
      return { type, caller_language: "en", callee_language: { kind: "answering_user", fallback: "en" } };
    case "record_call":
      // No notice to begin with, because whether one is needed is a legal question about who is calling
      // whom that a PBX is not in a position to answer for an operator. An hour is a generous ceiling
      // for one part of a recording and well inside the four hours the validator allows.
      return { type, announcement: null, max_secs: 3600 };
    // No bot named, which is not the same as picking one and not a placeholder either: with one bot it is
    // the bot, and with several the validator asks which rather than guessing. Naming the first bot here
    // would send calls to whichever was created first, and nothing on the canvas would have said so.
    case "voice_bot":
      return { type, bot: null, instructions: "", max_secs: 300 };
    // No bot named, for the same reason a voice block names none; ten seconds is how long a caller will
    // listen to ringing before wondering whether the call went through.
    case "prepare_voice_bot":
      return { type, bot: null, max_wait_secs: 10 };
    // One option out of the box, as a fresh IVR menu gets one: a menu with none can only ever take its
    // no-match port, and a new block ought to have somewhere to go.
    case "voice_menu":
      return { type, bot: null, instructions: "", options: [{ port: "option_1", description: "" }], max_secs: 120 };
    case "voicemail":
      return { type, mailbox: first.mailbox ?? "" };
    case "reject":
      return { type, cause: "not_allowed" };
    case "hang_up":
      return { type };
  }
}
