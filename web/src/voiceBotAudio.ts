// A voice bot's audio settings, as both consoles' Advanced tab offers them: the pure half, so it can be tested
// without rendering anything.
//
// What each setting takes, what it does and what every preset runs it at is the server's to say
// (`siphon_pbx_core::voice_bot_audio::catalogue`, served at `/voice-bot-audio` and `/operator/voice-bot-audio`).
// This file holds only the four group names and the rules for reading the catalogue: a setting the server does
// not describe is not offered, and a range is not restated here.
//
// A bot stores only the settings it changes. A row left alone is the preset's, and is sent as nothing at all,
// so a bot nobody tuned keeps every call exactly as it was.

import type {
  AudioSettingDescription,
  AudioSettingName,
  AudioValue,
  VoiceBotAudio,
  VoiceBotMedia,
} from "./api/types";

/** The groups, in the order the tab shows them, with what each is called on screen. */
export const AUDIO_GROUPS: { group: AudioSettingDescription["group"]; label: string }[] = [
  { group: "echo", label: "Echo" },
  { group: "noise", label: "Noise" },
  { group: "speech_detection", label: "Speech detection" },
  { group: "wire", label: "Wire" },
];

/** The settings of one group, in the server's order. */
export function settingsIn(
  catalogue: AudioSettingDescription[],
  group: AudioSettingDescription["group"],
): AudioSettingDescription[] {
  return catalogue.filter((each) => each.group === group);
}

/** What `media` runs a setting at, or null where nothing names it (the call's own wire rate). */
export function presetValue(description: AudioSettingDescription, media: VoiceBotMedia): AudioValue | null {
  return description.presets[media] ?? null;
}

/** Every setting as the engine will run it: the bot's own where it set one, the preset's otherwise. */
export function effectiveAudio(
  catalogue: AudioSettingDescription[],
  media: VoiceBotMedia,
  audio: VoiceBotAudio,
): Partial<Record<AudioSettingName, AudioValue | null>> {
  const running: Partial<Record<AudioSettingName, AudioValue | null>> = {};
  for (const description of catalogue) {
    const own = audio[description.setting];
    running[description.setting] = own !== undefined ? own : presetValue(description, media);
  }
  return running;
}

/**
 * Whether a setting does anything with the others as they stand, read off its `requires`: the echo settings
 * need the canceller on, the detector's settings need speech detection on (barge-in turns it on too), and the
 * energy detector's two need that detector. A row that does nothing is disabled rather than hidden, so the
 * tab says what would open it.
 */
export function applies(
  description: AudioSettingDescription,
  running: Partial<Record<AudioSettingName, AudioValue | null>>,
): boolean {
  const detecting = running.ws_vad === true || running.ws_barge_in === true;
  switch (description.requires) {
    case undefined:
      return true;
    case "echo_cancellation":
      return running.echo_cancellation === true;
    case "speech_detection":
      return detecting;
    case "energy_detector":
      return detecting && running.ws_vad_engine === "energy";
  }
}

/** Why a row is disabled, said on it, or null when it is not. */
export function whyNotApplicable(description: AudioSettingDescription): string | null {
  switch (description.requires) {
    case undefined:
      return null;
    case "echo_cancellation":
      return "Applies only while echo cancellation is on.";
    case "speech_detection":
      return "Applies only while speech detection or barge-in is on.";
    case "energy_detector":
      return "Applies only to the energy detector.";
  }
}

/** The settings with one changed. */
export function overriding(audio: VoiceBotAudio, setting: AudioSettingName, value: AudioValue): VoiceBotAudio {
  return { ...audio, [setting]: value };
}

/** The settings with one given back to the preset. */
export function resetting(audio: VoiceBotAudio, setting: AudioSettingName): VoiceBotAudio {
  const { [setting]: _dropped, ...rest } = audio;
  return rest;
}

/** How many settings the bot changes. */
export function changedCount(audio: VoiceBotAudio): number {
  return Object.keys(audio).length;
}

/** A value as a row shows it. */
export function shown(description: AudioSettingDescription, value: AudioValue | null): string {
  if (value === null) return "the call's own rate";
  if (typeof value === "boolean") return value ? "On" : "Off";
  if (typeof value === "number") return description.unit ? `${value} ${description.unit}` : String(value);
  return value;
}

/**
 * What is wrong with a number typed into a row, or null. Only the bounds the server served: the server checks
 * everything again, including the rules that turn on several settings at once, and names the setting it
 * refuses.
 */
export function numberProblem(description: AudioSettingDescription, value: number): string | null {
  if (!Number.isInteger(value)) return `${description.setting} takes ${description.allowed}.`;
  if (description.minimum !== undefined && value < description.minimum) {
    return `${description.setting} takes ${description.allowed}.`;
  }
  if (description.maximum !== undefined && value > description.maximum) {
    return `${description.setting} takes ${description.allowed}.`;
  }
  if (description.step !== undefined && value % description.step !== 0) {
    return `${description.setting} takes ${description.allowed}.`;
  }
  return null;
}

/** Every problem with the settings as typed, in the catalogue's order. */
export function audioProblems(catalogue: AudioSettingDescription[], audio: VoiceBotAudio): string[] {
  const problems: string[] = [];
  for (const description of catalogue) {
    const value = audio[description.setting];
    if (typeof value === "number") {
      const problem = numberProblem(description, value);
      if (problem) problems.push(problem);
    }
  }
  return problems;
}
