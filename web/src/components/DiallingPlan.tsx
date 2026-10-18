// The organisation's dialling conventions, on the settings page. What is typed here decides how a
// dialled number is read: which country it belongs to, and whether it is at home, abroad, premium or
// the emergency services.

import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { NumberPlan } from "../api/types";
import {
  NO_PLAN,
  type PlanForm,
  planChanged,
  planForm,
  planIsComplete,
  typeList,
} from "../dialling";
import { Field } from "./Fields";
import { Icon } from "./Icon";
import { toast, toastError } from "./Toasts";

export function DiallingPlan() {
  const [stored, setStored] = useState<NumberPlan | null>(null);
  // The lists' text lives beside the plan, so a separator just typed is not taken away again.
  const [editing, setEditing] = useState<PlanForm>(() => planForm(NO_PLAN));
  const form = editing.plan;
  const setForm = (plan: NumberPlan) => setEditing({ ...editing, plan });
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
  }, []);

  const changed = planChanged(form, stored);
  const complete = planIsComplete(form);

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
      toast("Dialling plan removed");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card panel stack">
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
      <Field label="Country code" hint="The country this organisation is in, without a +.">
        <input
          className="input mono"
          inputMode="numeric"
          value={form.country_code}
          placeholder="31"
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
          onChange={(event) => setEditing(typeList(editing, "emergency_numbers", event.target.value))}
        />
      </Field>
      <Field label="Premium prefixes" hint="Numbers at home that charge the caller a premium.">
        <input
          className="input mono"
          value={editing.typed.premium_prefixes}
          placeholder="90, 190"
          onChange={(event) => setEditing(typeList(editing, "premium_prefixes", event.target.value))}
        />
      </Field>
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
