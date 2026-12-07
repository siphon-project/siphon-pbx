// Settings: whether the organisation's people must sign in in two steps. An administrator's card. The
// deployment can require it of every organisation, and then the switch is locked on and says why.

import { useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { SecondFactorPolicy } from "../api/types";
import { policyRefusal, policyView } from "../secondFactorStanding";
import { useViewing, whyUnavailable } from "../view";
import { SwitchRow } from "./Fields";
import { Icon } from "./Icon";
import { toast, toastError } from "./Toasts";
import { TwoStepSignIn } from "./TwoStepSignIn";

export function SecondFactorPolicyCard() {
  const [policy, setPolicy] = useState<SecondFactorPolicy | null>(null);
  const [busy, setBusy] = useState(false);
  const [refusal, setRefusal] = useState<{ message: string; enrolFirst: boolean } | null>(null);
  const [enrolling, setEnrolling] = useState(false);
  const viewing = useViewing();

  const load = useCallback(() => {
    api.organisation.secondFactorPolicy().then(setPolicy, toastError);
  }, []);
  useEffect(load, [load]);

  const set = async (required: boolean) => {
    setBusy(true);
    setRefusal(null);
    try {
      setPolicy(await api.organisation.setSecondFactorRequired(required));
      toast(required ? "Two-step sign-in is now required" : "Two-step sign-in is no longer required");
    } catch (error) {
      const said = policyRefusal(error);
      if (said) setRefusal(said);
      else toastError(error);
    } finally {
      setBusy(false);
    }
  };

  if (!policy) {
    return (
      <div className="card panel stack">
        <div className="panel-head">
          <h2>Two-step sign-in</h2>
        </div>
        <div className="loading">Loading…</div>
      </div>
    );
  }

  const shown = policyView(policy);
  // An operator acting as the organisation has no account in it to set a factor up for, and the API refuses
  // the change to them anyway.
  const readOnly = viewing !== null;
  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Two-step sign-in</h2>
      </div>
      <SwitchRow
        label="Require two-step sign-in"
        hint={shown.note}
        on={shown.on}
        onChange={(on) => void set(on)}
        disabled={busy || shown.locked || readOnly}
      />
      {shown.on ? (
        <p className="muted" style={{ margin: 0 }}>
          {shown.graceNote} A passkey counts. The users page shows who has set one up.
        </p>
      ) : null}
      {readOnly ? <span className="hint">{whyUnavailable("own-account")}</span> : null}
      {refusal ? (
        <div className="notice warn">
          <Icon name="warning" />
          <span>{refusal.message}</span>
          {refusal.enrolFirst ? (
            <button className="btn small" type="button" style={{ marginLeft: "auto" }} onClick={() => setEnrolling(true)}>
              Set up
            </button>
          ) : null}
        </div>
      ) : null}
      {enrolling ? (
        <TwoStepSignIn
          secondFactor={api.secondFactor}
          onClose={() => {
            setEnrolling(false);
            load();
          }}
        />
      ) : null}
    </div>
  );
}
