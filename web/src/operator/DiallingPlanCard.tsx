// An organisation's dialling plan, as the operator sets it: how a plan reaches an organisation created before
// one was required, without entering it.

import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { CountryPlan, NumberPlan, OrganisationRecord } from "../api/types";
import { DiallingPlanPanel } from "../components/DiallingPlan";
import { toastError } from "../components/Toasts";

export function DiallingPlanCard({
  id,
  record,
  onRecord,
}: {
  id: string;
  record: OrganisationRecord;
  onRecord: (record: OrganisationRecord) => void;
}) {
  const [countries, setCountries] = useState<CountryPlan[]>([]);
  useEffect(() => {
    api.operator.diallingPlans().then(setCountries, toastError);
  }, []);

  const save = async (plan: NumberPlan) => {
    const state = await api.operator.organisations.setDiallingPlan(id, plan);
    onRecord({ ...record, dialling_plan: state.plan });
  };

  // The record is read already, so the plan it carries is known: there is nothing more to load.
  return <DiallingPlanPanel stored={record.dialling_plan} loaded countries={countries} onSave={save} />;
}
