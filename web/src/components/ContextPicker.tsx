// The choice of what a voice bot is told about each call, drawn from the catalogue the server serves. The
// sentence under it is the server's own, printed as it stands; until the catalogue has loaded there is no
// sentence and only the setting already chosen is offered, so nothing is said that the server did not say.

import type { VoiceBotContext, VoiceBotContextDescription } from "../api/types";
import { contextChoices, contextSends } from "../voiceBotContext";
import { Field } from "./Fields";

export function ContextPicker({
  served,
  value,
  onChange,
  note,
  closed,
}: {
  served: VoiceBotContextDescription[] | null;
  value: VoiceBotContext;
  onChange: (value: VoiceBotContext) => void;
  /** Said after the server's sentence, about this console rather than about what is sent. */
  note?: string;
  /** Why the choice cannot be changed here, which disables it; undefined when it can. */
  closed?: string;
}) {
  const sends = contextSends(served, value);
  const choices = served ? contextChoices(served) : [];
  return (
    <Field label="What it is told about each call" hint={sends ? [sends, note].filter(Boolean).join(" ") : "Loading…"}>
      <select
        className="select"
        value={value}
        onChange={(event) => onChange(event.target.value as VoiceBotContext)}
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
