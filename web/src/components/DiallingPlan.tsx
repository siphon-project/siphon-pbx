// The organisation's dialling conventions: the fields, shared by the settings page and the operator's
// create-organisation form, and the settings page's own panel. What is typed here decides how a dialled
// number is read: which country it belongs to, and whether it is at home, abroad, premium or the emergency
// services.

import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { CountryPlan, NumberPlan } from "../api/types";
import {
  ANOTHER_COUNTRY,
  NO_PLAN,
  type PlanForm,
  countryOfPlan,
  planChanged,
  planForm,
  planIsComplete,
  typeList,
} from "../dialling";
import { Field } from "./Fields";
import { Icon } from "./Icon";
import { toast, toastError } from "./Toasts";

/** A plan's fields, with a country picker that fills them from the built-in table. `country` is a table
 *  code, ANOTHER_COUNTRY for a plan typed by hand, or empty while none is picked. */
export function DiallingPlanFields({
  editing,
  onEdit,
  countries,
  country,
  onCountry,
}: {
  editing: PlanForm;
  onEdit: (form: PlanForm) => void;
  countries: CountryPlan[];
  country: string;
  onCountry: (code: string) => void;
}) {
  const form = editing.plan;
  const setForm = (plan: NumberPlan) => onEdit({ ...editing, plan });
  return (
    <>
      <Field label="Country" hint="Fills in the plan below, which stays yours to change.">
        <select className="select" value={country} onChange={(event) => onCountry(event.target.value)} required>
          <option value="" disabled>
            Choose a country
          </option>
          {countries.map((candidate) => (
            <option key={candidate.code} value={candidate.code}>
              {candidate.name}
            </option>
          ))}
          <option value={ANOTHER_COUNTRY}>Another country: type the plan below</option>
        </select>
      </Field>
      <Field label="Country code" hint="The country this organisation is in, without a +.">
        <input
          className="input mono"
          inputMode="numeric"
          value={form.country_code}
          placeholder="31"
          required
          onChange={(event) => setForm({ ...form, country_code: event.target.value.trim() })}
        />
      </Field>
      <Field
        label="National prefix"
        hint="Dialled before a number in the same country. Leave empty in a country that has none."
      >
        <input
          className="input mono"
          inputMode="numeric"
          value={form.national_prefix}
          placeholder="0"
          onChange={(event) => setForm({ ...form, national_prefix: event.target.value.trim() })}
        />
      </Field>
      <Field label="International prefix" hint="Dialled before a number in another country.">
        <input
          className="input mono"
          inputMode="numeric"
          value={form.international_prefix}
          placeholder="00"
          required
          onChange={(event) => setForm({ ...form, international_prefix: event.target.value.trim() })}
        />
      </Field>
      <Field
        label="Emergency numbers"
        hint="Always reachable, whatever a caller is otherwise allowed to dial."
      >
        <input
          className="input mono"
          value={editing.typed.emergency_numbers}
          placeholder="112, 911"
          onChange={(event) => onEdit(typeList(editing, "emergency_numbers", event.target.value))}
        />
      </Field>
      <Field label="Premium prefixes" hint="Numbers at home that charge the caller a premium. None are filled in for you.">
        <input
          className="input mono"
          value={editing.typed.premium_prefixes}
          placeholder="90, 190"
          onChange={(event) => onEdit(typeList(editing, "premium_prefixes", event.target.value))}
        />
      </Field>
    </>
  );
}

/** The country the picker shows for a plan on the settings page: the table's, when the plan is exactly one
 *  of them; "another country" for any other complete plan; none for an empty one. */
function countryShown(countries: CountryPlan[], plan: NumberPlan): string {
  const country = countryOfPlan(countries, plan);
  if (country) return country.code;
  return planIsComplete(plan) ? ANOTHER_COUNTRY : "";
}

export function DiallingPlan() {
  const [stored, setStored] = useState<NumberPlan | null>(null);
  // The lists' text lives beside the plan, so a separator just typed is not taken away again.
  const [editing, setEditing] = useState<PlanForm>(() => planForm(NO_PLAN));
  const [countries, setCountries] = useState<CountryPlan[]>([]);
  // Picked by hand, so a plan typed for another country keeps saying so while it matches none.
  const [picked, setPicked] = useState<string | null>(null);
  const form = editing.plan;
  const [loaded, setLoaded] = useState(false);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    api.organisation.diallingPlan().then(
      (state) => {
        setStored(state.plan);
        setEditing(planForm(state.plan ?? NO_PLAN));
        setLoaded(true);
      },
      (error) => {
        toastError(error);
        setLoaded(true);
      },
    );
    api.organisation.diallingPlans().then(setCountries, toastError);
  }, []);

  const changed = planChanged(form, stored);
  const complete = planIsComplete(form);
  const shown = countryShown(countries, form);
  const country = picked === ANOTHER_COUNTRY && shown === ANOTHER_COUNTRY ? picked : shown;

  const chooseCountry = (code: string) => {
    setPicked(code);
    const chosen = countries.find((candidate) => candidate.code === code);
    if (chosen) setEditing(planForm(chosen.plan));
  };

  const save = async () => {
    setBusy(true);
    try {
      const state = await api.organisation.setDiallingPlan(form);
      setStored(state.plan);
      setEditing(planForm(state.plan ?? NO_PLAN));
      toast("Dialling plan saved");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  const clear = async () => {
    setBusy(true);
    try {
      await api.organisation.setDiallingPlan(null);
      setStored(null);
      setEditing(planForm(NO_PLAN));
      setPicked(null);
      toast("Dialling plan removed");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card panel stack" id="dialling-plan">
      <div className="panel-head">
        <h2>Dialling</h2>
      </div>
      {loaded && !stored ? (
        <div className="notice warn">
          <Icon name="warning" />
          <span>
            No dialling plan yet. Until there is one, a flow cannot tell a number at home from one
            abroad, and an outbound call has nothing to route on.
          </span>
        </div>
      ) : null}
      <DiallingPlanFields
        editing={editing}
        onEdit={setEditing}
        countries={countries}
        country={country}
        onCountry={chooseCountry}
      />
      <div className="panel-foot">
        <button
          className="btn primary"
          type="button"
          disabled={!changed || !complete || busy}
          onClick={() => void save()}
        >
          {busy ? "Saving…" : changed ? "Save dialling plan" : "Saved"}
        </button>
        {stored ? (
          <button className="btn" type="button" disabled={busy} onClick={() => void clear()}>
            Remove
          </button>
        ) : null}
      </div>
    </div>
  );
}
