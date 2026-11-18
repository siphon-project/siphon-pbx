// Reading and writing the organisation's dialling plan in a form: the lists are typed as text, and
// the comparison decides whether Save has anything to do. Kept apart from the panel so both are tested.

import type { CountryPlan, NumberPlan } from "./api/types";

/** An empty plan, as the form starts when the organisation has none. */
export const NO_PLAN: NumberPlan = {
  country_code: "",
  national_prefix: "",
  international_prefix: "",
  emergency_numbers: [],
  premium_prefixes: [],
  extension_digits: 6,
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
    form.extension_digits !== saved.extension_digits ||
    formatNumberList(form.emergency_numbers) !== formatNumberList(saved.emergency_numbers) ||
    formatNumberList(form.premium_prefixes) !== formatNumberList(saved.premium_prefixes)
  );
}

/** Whether the form says enough to be a plan at all. The server has the last word on the details. */
export function planIsComplete(form: NumberPlan): boolean {
  return form.country_code.trim() !== "" && form.international_prefix.trim() !== "";
}

/** The country picker's choice for a plan typed by hand, for a country the built-in table does not have. */
export const ANOTHER_COUNTRY = "other";

/** The country of the table a time zone is in, or null when no country in it has the zone. */
export function countryForZone(countries: CountryPlan[], zone: string): CountryPlan | null {
  return countries.find((country) => country.time_zones.includes(zone)) ?? null;
}

/** The country of the table whose plan `plan` is exactly, or null once it differs from all of them. Where
 *  countries share a plan (the North American Numbering Plan), the first by name is the answer. */
export function countryOfPlan(countries: CountryPlan[], plan: NumberPlan): CountryPlan | null {
  return countries.find((country) => !planChanged(plan, country.plan)) ?? null;
}

/**
 * The plan part of the create-organisation form: the country picked (a table code, ANOTHER_COUNTRY, or
 * empty while there is none), the plan form, and whether the operator has made it theirs. Until they have,
 * the country follows the time zone; once they pick a country or type in a field, it no longer does.
 */
export interface CreatePlan {
  country: string;
  form: PlanForm;
  chosen: boolean;
}

/** The form's country after the zone the organisation is in, while the operator has not chosen one. */
function suggested(countries: CountryPlan[], zone: string): CreatePlan {
  const country = countryForZone(countries, zone);
  return { country: country?.code ?? "", form: planForm(country?.plan ?? NO_PLAN), chosen: false };
}

/** The form as it opens, on the zone the organisation starts in. */
export function createPlan(countries: CountryPlan[], zone: string): CreatePlan {
  return suggested(countries, zone);
}

/** The form after the operator picks a time zone. */
export function pickZone(state: CreatePlan, countries: CountryPlan[], zone: string): CreatePlan {
  return state.chosen ? state : suggested(countries, zone);
}

/** The form after the operator picks a country: one from the table fills the whole plan; another country
 *  keeps what is there, to be typed over. */
export function pickCountry(state: CreatePlan, countries: CountryPlan[], code: string): CreatePlan {
  const country = countries.find((candidate) => candidate.code === code);
  return { country: code, form: country ? planForm(country.plan) : state.form, chosen: true };
}

/** The form after the operator types in one of the plan's fields. */
export function editPlan(state: CreatePlan, form: PlanForm): CreatePlan {
  return { ...state, form, chosen: true };
}

/** Whether the organisation's console warns that it has no dialling plan: to whoever may read and set it (an
 *  administrator, an operator acting as one, a member granted the settings section), once the plan has been
 *  read and is missing, on every page but the settings page, which says so itself beside the fields that fix it. */
export function warnsOfMissingPlan(mayRead: boolean, path: string, plan: NumberPlan | null | undefined): boolean {
  return mayRead && plan === null && !path.startsWith("/settings");
}
