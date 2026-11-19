// The numbers an organisation owns, as the list under Trunks keeps them: what an extension's caller ID or a
// flow's fixed caller ID is chosen from, and what an inbound block is checked against. The server is what
// holds a choice to the list, so this only has to offer the right ones.

import { useDirectory } from "./directory";
import type { NumberChoice as NumberRange } from "./api/types";

/** The most numbers of one block that are listed. A block of thousands is a number plan, not a picker. */
export const LARGEST_BLOCK_LISTED = 100;

const withoutPlus = (number: string) => number.replace(/^\+/, "");

/** Every number of the organisation's list that a picker offers, each with a plus: a block of up to
 *  `LARGEST_BLOCK_LISTED` numbers is listed number by number, a larger one is left out. */
export function ownNumbers(entries: NumberRange[]): string[] {
  const listed = new Set<string>();
  for (const entry of entries) {
    const first = Number(withoutPlus(entry.from));
    const last = Number(withoutPlus(entry.to));
    if (!Number.isSafeInteger(first) || !Number.isSafeInteger(last) || last < first) continue;
    if (last - first + 1 > LARGEST_BLOCK_LISTED) continue;
    for (let value = first; value <= last; value += 1) listed.add(`+${value}`);
  }
  return [...listed].sort();
}

/** Whether every number from `first` to `last` is inside the organisation's list, adjoining entries counting
 *  as one: the same rule the server's validator holds a flow's claim to. */
function covered(entries: NumberRange[], first: number, last: number): boolean {
  const spans = entries
    .map((entry) => [Number(withoutPlus(entry.from)), Number(withoutPlus(entry.to))] as const)
    .filter(([from, to]) => Number.isSafeInteger(from) && Number.isSafeInteger(to))
    .sort((a, b) => a[0] - b[0]);
  let reached = first - 1;
  for (const [from, to] of spans) {
    if (from > reached + 1) break;
    reached = Math.max(reached, to);
    if (reached >= last) return true;
  }
  return reached >= last;
}

/** The numbers an inbound block names that are not among the organisation's, which the server would refuse at
 *  publish. A number the list cannot hold (under 7 digits, or with a leading 0) is not held to it, as the
 *  server leaves it. */
export function unownedClaims(numbers: string[], entries: NumberRange[]): string[] {
  return numbers.filter((number) => {
    const digits = withoutPlus(number);
    if (!/^[1-9][0-9]{6,14}$/.test(digits)) return false;
    return !covered(entries, Number(digits), Number(digits));
  });
}

/** The blocks of an inbound block that are not all among the organisation's numbers. */
export function unownedBlocks(blocks: { from: string; to: string }[], entries: NumberRange[]): string[] {
  return blocks
    .filter((block) => {
      const first = withoutPlus(block.from);
      const last = withoutPlus(block.to);
      if (!/^[1-9][0-9]{6,14}$/.test(first) || !/^[1-9][0-9]{6,14}$/.test(last)) return false;
      return !covered(entries, Number(first), Number(last));
    })
    .map((block) => `${block.from}-${block.to}`);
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

/** The organisation's own numbers as the directory holds them, listed for a picker. Empty until they arrive,
 *  and for a member who may read neither the list nor the designer's choices, which a picker shows as no
 *  numbers to choose rather than as an error. */
export function useOwnNumbers(): string[] {
  return ownNumbers(useDirectory().numbers);
}

/** The entries of the organisation's list, for a check beside a field. */
export function useOwnedEntries(): NumberRange[] {
  return useDirectory().numbers;
}
