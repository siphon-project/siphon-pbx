// How much of each call a voice bot's brief carries, as both consoles offer it: the operator's for the bot
// the deployment provides, an organisation's for its own bots.
//
// What each setting SENDS is the server's to say (`siphon_pbx_core::call_context::BotContext::sends`, served
// at `/voice-bot-contexts` and `/operator/voice-bot-contexts`, and on every stored bot as `context_sends`),
// as an AI provider's `sends` is: no sentence about what leaves the machine is written here. This file holds
// only the short names a picker shows, and the choices come from the served catalogue, so a setting the
// server does not describe is not offered.

import type { VoiceBotContext, VoiceBotContextDescription } from "./api/types";

/** The short name a picker shows for each setting. Not a disclosure: the served sentence is shown beside it. */
const LABELS: Record<VoiceBotContext, string> = {
  none: "Nothing about the call",
  organisation: "Whose call it is",
  full: "Whose call, and who called",
};

export interface ContextChoice {
  value: VoiceBotContext;
  label: string;
  /** The server's sentence, printed as it stands. */
  sends: string;
}

/** The choices a picker offers, in the server's order, each with the server's sentence. */
export function contextChoices(served: VoiceBotContextDescription[]): ContextChoice[] {
  return served.map((each) => ({ value: each.context, label: LABELS[each.context], sends: each.sends }));
}

/** What the server says a bot set to `value` is told, or null while the catalogue has not loaded. */
export function contextSends(served: VoiceBotContextDescription[] | null, value: VoiceBotContext): string | null {
  return served?.find((each) => each.context === value)?.sends ?? null;
}
