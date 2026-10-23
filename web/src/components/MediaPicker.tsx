// The choice of how the media engine treats a voice bot's audio, drawn from the catalogue the server
// serves. The sentence under it is the server's own; until the catalogue has loaded only the setting already
// chosen is offered, so nothing is said that the server did not say.

import type { VoiceBotMedia, VoiceBotMediaDescription } from "../api/types";
import { mediaChoices, mediaDescribes } from "../voiceBotMedia";
import { Field } from "./Fields";

export function MediaPicker({
  served,
  value,
  onChange,
  closed,
}: {
  served: VoiceBotMediaDescription[] | null;
  value: VoiceBotMedia;
  onChange: (value: VoiceBotMedia) => void;
  /** Why the choice cannot be changed here, which disables it; undefined when it can. */
  closed?: string;
}) {
  const describes = mediaDescribes(served, value);
  const choices = served ? mediaChoices(served) : [];
  return (
    <Field label="Who runs the turns" hint={describes ?? "Loading…"}>
      <select
        className="select"
        value={value}
        onChange={(event) => onChange(event.target.value as VoiceBotMedia)}
        disabled={closed !== undefined || served === null}
        title={closed}
      >
        {choices.length ? (
          choices.map((choice) => (
            <option key={choice.value} value={choice.value}>
              {choice.label}
            </option>
          ))
        ) : (
          <option value={value}>{value}</option>
        )}
      </select>
    </Field>
  );
}
