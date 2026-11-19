// The organisation's numbers as the Trunks page edits them: what is typed, what is sent, and how an entry reads.

import { api } from "./api/client";
import type { NumberEntry, OrganisationNumber, Trunk } from "./api/types";
import { refresh } from "./directory";

/** A number or block as typed. `to` empty is a single number. */
export interface NumberForm {
  from: string;
  to: string;
  label: string;
  /** The trunk to assign it to, or "" for none. */
  trunk: string;
}

export const blankNumberForm = (trunk = ""): NumberForm => ({ from: "", to: "", label: "", trunk });

const digitsOf = (number: string) => number.trim().replace(/^\+/, "");
const NUMBER = /^[1-9][0-9]{6,14}$/;

/** What is wrong with the form before anything is sent, or null. The server checks again. */
export function numberProblem(form: NumberForm): string | null {
  const first = digitsOf(form.from);
  if (!NUMBER.test(first)) return "A number is 7 to 15 digits, not starting with 0, with an optional leading +.";
  if (form.to.trim() === "") return null;
  const last = digitsOf(form.to);
  if (!NUMBER.test(last)) return "The last number of a block is 7 to 15 digits too, not starting with 0.";
  if (last.length !== first.length) return "Both ends of a block need the same number of digits.";
  if (BigInt(first) > BigInt(last)) return "The first number of a block is higher than its last.";
  return null;
}

/** The entry the API takes from the form. */
export function numberEntry(form: NumberForm): NumberEntry {
  const to = form.to.trim();
  return {
    from: form.from.trim(),
    to: to === "" ? null : to,
    label: form.label.trim() === "" ? null : form.label.trim(),
    trunk: form.trunk === "" ? null : form.trunk,
  };
}

/** One entry in words: the number, or the block with its size. */
export function describeNumber(entry: OrganisationNumber): string {
  if (entry.from === entry.to) return entry.from;
  const size = BigInt(digitsOf(entry.to)) - BigInt(digitsOf(entry.from)) + 1n;
  return `${entry.from} to ${entry.to} (${size} numbers)`;
}

/** The entries assigned to `trunk`, in number order. */
export function numbersOf(entries: OrganisationNumber[], trunk: string): OrganisationNumber[] {
  return entries.filter((entry) => entry.trunk === trunk);
}

/** The numbers a trunk may present: every single number of its own entries and the numbers of its small
 *  blocks, as `+digits`, and the one it presents now when it is among them or not (so it still shows). */
export function presentable(entries: OrganisationNumber[], trunk: Trunk, largestBlock = 100): string[] {
  const listed = new Set<string>();
  for (const entry of numbersOf(entries, trunk.id)) {
    const first = Number(digitsOf(entry.from));
    const last = Number(digitsOf(entry.to));
    if (last - first + 1 > largestBlock) continue;
    for (let value = first; value <= last; value += 1) listed.add(`+${value}`);
  }
  return [...listed].sort();
}

/** The entries with no trunk, shown so none is lost sight of. */
export function unassigned(entries: OrganisationNumber[]): OrganisationNumber[] {
  return entries.filter((entry) => entry.trunk === null);
}

/** Add an entry, then reload the directory so every picker offers it. */
export async function addNumber(form: NumberForm): Promise<OrganisationNumber> {
  const added = await api.trunks.numbers.add(numberEntry(form));
  await refresh("numbers");
  return added;
}

/** Assign an entry to a trunk, or to none. A trunk that loses a number it presented stops presenting it, so
 *  the trunks are reloaded by the caller. */
export async function assignNumber(id: string, trunk: string | null): Promise<OrganisationNumber> {
  const assigned = await api.trunks.numbers.assign(id, trunk);
  await refresh("numbers", "trunks");
  return assigned;
}

/** Remove an entry. */
export async function removeNumber(id: string): Promise<void> {
  await api.trunks.numbers.remove(id);
  await refresh("numbers");
}

/** Say which of the trunk's numbers it presents, or null for the carrier's choice. */
export async function presentNumber(trunk: string, number: string | null): Promise<Trunk> {
  const updated = await api.trunks.setPresentedNumber(trunk, number);
  await refresh("trunks");
  return updated;
}
