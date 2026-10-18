// Reading and writing the organisation's dialling plan in a form: the lists are typed as text, and
// the comparison decides whether Save has anything to do. Kept apart from the panel so both are tested.

import type { NumberPlan } from "./api/types";

/** An empty plan, as the form starts when the organisation has none. */
export const NO_PLAN: NumberPlan = {
  country_code: "",
  national_prefix: "",
  international_prefix: "",
  emergency_numbers: [],
  premium_prefixes: [],
};

/**
 * The numbers in a typed list. Separated by commas, spaces or new lines, because people paste them
 * every one of those ways; anything that is not a digit is dropped, so a pasted `+31 6` cannot become
 * a prefix that matches nothing.
 */
export function parseNumberList(text: string): string[] {
  const seen = new Set<string>();
  for (const part of text.split(/[\s,;]+/)) {
    const digits = part.replace(/[^0-9]/g, "");
    if (digits) seen.add(digits);
  }
  return [...seen];
}

/** A stored list as one line to type in. */
export function formatNumberList(values: string[]): string {
  return values.join(", ");
}

/** The plan's two lists, which are typed as text. */
export type NumberList = "emergency_numbers" | "premium_prefixes";

/**
 * The form: the plan it would save, and each list as it was typed. The text is kept as typed rather
 * than written back from the numbers read out of it, which would take away a comma or a space the
 * moment it was typed, before the number after it.
 */
export interface PlanForm {
  plan: NumberPlan;
  typed: Record<NumberList, string>;
}

/** The form for a plan, as it starts when the plan is loaded or saved. */
export function planForm(plan: NumberPlan): PlanForm {
  return {
    plan,
    typed: {
      emergency_numbers: formatNumberList(plan.emergency_numbers),
      premium_prefixes: formatNumberList(plan.premium_prefixes),
    },
  };
}

/** The form after `text` is typed into one of its lists. */
export function typeList(form: PlanForm, list: NumberList, text: string): PlanForm {
  return { plan: { ...form.plan, [list]: parseNumberList(text) }, typed: { ...form.typed, [list]: text } };
}

/** Whether the form holds anything the stored plan does not. */
export function planChanged(form: NumberPlan, stored: NumberPlan | null): boolean {
  const saved = stored ?? NO_PLAN;
  return (
    form.country_code !== saved.country_code ||
    form.national_prefix !== saved.national_prefix ||
    form.international_prefix !== saved.international_prefix ||
    formatNumberList(form.emergency_numbers) !== formatNumberList(saved.emergency_numbers) ||
    formatNumberList(form.premium_prefixes) !== formatNumberList(saved.premium_prefixes)
  );
}

/** Whether the form says enough to be a plan at all. The server has the last word on the details. */
export function planIsComplete(form: NumberPlan): boolean {
  return form.country_code.trim() !== "" && form.international_prefix.trim() !== "";
}
