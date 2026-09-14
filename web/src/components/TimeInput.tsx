// A clock time typed on a 24-hour clock as HH:MM. A native time input follows the browser's locale,
// which shows AM and PM in some, beside summaries and a status line that read 24-hour.

import { useState } from "react";
import { parseClock } from "../clock";

/**
 * The value is whatever was typed, so a half-typed time is not rewritten under the cursor. Leaving
 * the field puts a time it can read in HH:MM form (`930` becomes `09:30`); one it cannot read stays
 * as typed and is marked, and the page holding it does not save it. The page can mark a time it can
 * read too, when it cannot take it (an end that is not after its start).
 */
export function TimeInput({
  value,
  onChange,
  allowEndOfDay = false,
  refused = false,
  label,
}: {
  value: string;
  onChange: (text: string) => void;
  /** Accept `24:00`, which only the end of a range may be. */
  allowEndOfDay?: boolean;
  /** Mark the time although it can be read, because the page cannot take it. */
  refused?: boolean;
  label?: string;
}) {
  const [editing, setEditing] = useState(false);
  const invalid = !editing && (refused || parseClock(value, { allowEndOfDay }) === null);
  return (
    <input
      className={invalid ? "input mono time-input invalid" : "input mono time-input"}
      type="text"
      autoComplete="off"
      spellCheck={false}
      placeholder="HH:MM"
      aria-label={label}
      aria-invalid={invalid}
      value={value}
      onFocus={() => setEditing(true)}
      onChange={(event) => onChange(event.target.value)}
      onBlur={() => {
        setEditing(false);
        const normalised = parseClock(value, { allowEndOfDay });
        if (normalised !== null && normalised !== value) onChange(normalised);
      }}
    />
  );
}
