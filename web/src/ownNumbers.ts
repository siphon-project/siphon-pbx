// The numbers an organisation owns, as far as the console can list them: what its live flows name outright
// and the numbers inside the blocks they claim. What a caller ID may be set to is one of these, and the server
// is what holds it to that, so this only has to offer the right choices.

import { useEffect, useState } from "react";
import { api } from "./api/client";
import type { FlowSummary } from "./api/types";

/** The most numbers of one block that are listed. A block of thousands is a number plan, not a picker. */
export const LARGEST_BLOCK_LISTED = 100;

const withoutPlus = (number: string) => number.replace(/^\+/, "");

/** Every number the flows claim, once each, named ones first as written, then each listed block's numbers. */
export function ownNumbers(flows: FlowSummary[]): string[] {
  const listed = new Map<string, string>();
  for (const flow of flows) {
    for (const number of flow.numbers) {
      if (!listed.has(withoutPlus(number))) listed.set(withoutPlus(number), number);
    }
  }
  for (const flow of flows) {
    for (const range of flow.ranges) {
      const first = Number(withoutPlus(range.from));
      const last = Number(withoutPlus(range.to));
      if (!Number.isSafeInteger(first) || !Number.isSafeInteger(last) || last < first) continue;
      if (last - first + 1 > LARGEST_BLOCK_LISTED) continue;
      for (let value = first; value <= last; value += 1) {
        const digits = String(value);
        if (!listed.has(digits)) listed.set(digits, `+${digits}`);
      }
    }
  }
  return [...listed.values()].sort();
}

/** One choice in a picker of the organisation's numbers. */
export interface NumberChoice {
  value: string;
  label: string;
  /** The stored value is not one of the organisation's numbers (any more), shown so it can be seen and changed. */
  unlisted: boolean;
}

/** The choices for a picker whose stored value is `current`: every own number, and `current` too when it is
 *  not one of them, so an old setting still renders as what it is rather than as something else. */
export function numberChoices(own: string[], current: string | null): NumberChoice[] {
  const choices: NumberChoice[] = own.map((value) => ({ value, label: value, unlisted: false }));
  if (current && !own.some((value) => withoutPlus(value) === withoutPlus(current))) {
    choices.unshift({ value: current, label: `${current} (not one of the organisation's numbers)`, unlisted: true });
  }
  return choices;
}

/** The organisation's own numbers, read once when the component shows. Empty until they arrive, and when
 *  they cannot be read, which the picker shows as no numbers to choose rather than as an error. */
export function useOwnNumbers(): string[] {
  const [numbers, setNumbers] = useState<string[]>([]);
  useEffect(() => {
    let current = true;
    api.flows.list().then(
      (flows) => {
        if (current) setNumbers(ownNumbers(flows));
      },
      () => {},
    );
    return () => {
      current = false;
    };
  }, []);
  return numbers;
}
