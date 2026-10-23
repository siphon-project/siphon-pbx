// How the media engine treats a voice bot's audio, as both consoles offer it: who owns turn taking on the
// call, the engine or the bot.
//
// What each setting DOES is the server's to say (`siphon_pbx_core::voice_bot_media::BotMedia::describes`,
// served at `/voice-bot-media` and `/operator/voice-bot-media`, and on every stored bot as
// `media_describes`): this file holds only the short names a picker shows, and the choices come from the
// served catalogue, so a setting the server does not describe is not offered.

import type { VoiceBotMedia, VoiceBotMediaDescription } from "./api/types";

/** The short name a picker shows for each setting. The served sentence is shown beside it. */
const LABELS: Record<VoiceBotMedia, string> = {
  engine_turns: "The media engine runs the turns",
  bot_turns: "The bot runs its own turns",
  raw: "Raw audio",
};

export interface MediaChoice {
  value: VoiceBotMedia;
  label: string;
  /** The server's sentence, printed as it stands. */
  describes: string;
}

/** The choices a picker offers, in the server's order, each with the server's sentence. */
export function mediaChoices(served: VoiceBotMediaDescription[]): MediaChoice[] {
  return served.map((each) => ({ value: each.media, label: LABELS[each.media], describes: each.describes }));
}

/** What the server says a bot set to `value` gets, or null while the catalogue has not loaded. */
export function mediaDescribes(served: VoiceBotMediaDescription[] | null, value: VoiceBotMedia): string | null {
  return served?.find((each) => each.media === value)?.describes ?? null;
}
