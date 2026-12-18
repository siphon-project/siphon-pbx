// What the live-calls page says about a call that is up: who it is with, and how long it has been going.

import type { LiveCallView } from "./api/types";
import { type Directory, extensionName } from "./directory";
import { OPERATOR_VOICE_BOT } from "./voiceBot";

/** An extension as a person reads it: `201 Alex Morgan`, or just the number when it has no name here. */
function extensionWords(directory: Directory, number: string): string {
  const name = extensionName(directory, number);
  return name ? `${number} ${name}` : number;
}

/** A bot by its name where the directory has it, and as a bot that is gone where it does not. */
function botWords(directory: Directory, bot: string): string {
  if (bot === OPERATOR_VOICE_BOT) return `bot ${directory.providedVoiceBot?.[0]?.name ?? "provided by the operator"}`;
  const name = directory.voiceBots?.find((candidate) => candidate.id === bot)?.name;
  return name ? `bot ${name}` : "a bot";
}

/** Who the call is with right now, in a few words. */
export function callParty(call: LiveCallView, directory: Directory): string {
  if (call.connected_to) return `Talking to ${extensionWords(directory, call.connected_to)}`;
  if (call.bot) return `Talking to ${botWords(directory, call.bot)}`;
  if (call.ringing.length > 0) {
    return `Ringing ${call.ringing.map((number) => extensionWords(directory, number)).join(", ")}`;
  }
  return call.answered_at ? "Answered, in the flow" : "In the flow, not answered";
}

/** Where the call is in its flow: the flow, its version and the block, or just the flow when none is named. */
export function callPlace(call: LiveCallView): string {
  const flow = `${call.flow_name} v${call.flow_version}`;
  return call.block ? `${flow}, ${call.block}` : flow;
}

/** How long the call has been up, as `0:42` or `1:05:09`, from its start to `now`. */
export function callAge(call: LiveCallView, now: number = Date.now()): string {
  const started = Date.parse(call.started_at);
  if (Number.isNaN(started)) return "";
  const total = Math.max(0, Math.round((now - started) / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = String(total % 60).padStart(2, "0");
  return hours ? `${hours}:${String(minutes).padStart(2, "0")}:${seconds}` : `${minutes}:${seconds}`;
}

/** Whether the page offers a translate toggle for the call: the organisation has a translator and the call is
 *  connected to one of its extensions, which is where there are two parties to translate between. The server
 *  still decides (a party with no spoken language is refused with the reason). */
export function canTranslate(call: LiveCallView, translatorAvailable: boolean): boolean {
  return translatorAvailable && call.connected_to !== null;
}

/** What pressing the toggle asks for: switching translation on for a call that is not translated, off for one
 *  that is, and nothing while a switched-off split is still being taken down. */
export function translationRequest(call: LiveCallView): boolean | null {
  switch (call.translation) {
    case "off":
      return true;
    case "on":
      return false;
    case "ending":
      return null;
  }
}

/** The toggle's label for the call's translation state. */
export function translationLabel(call: LiveCallView): string {
  switch (call.translation) {
    case "off":
      return "Translate";
    case "on":
      return "Translating";
    case "ending":
      return "Stopping…";
  }
}

/** What the page says when some node could not be asked, so its calls may be missing. */
export function unreachableWords(nodes: string[]): string | null {
  if (nodes.length === 0) return null;
  return `${nodes.length === 1 ? "Node" : "Nodes"} ${nodes.join(", ")} did not answer, so ${
    nodes.length === 1 ? "its" : "their"
  } calls may be missing from this list.`;
}
