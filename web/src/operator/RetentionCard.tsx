// An organisation's retention as the operator sets it: each value within the operator's range whatever
// organisations may change themselves, and the legal hold, which only the operator places and lifts.

import { useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { OrganisationRetention, RetentionKind } from "../api/types";
import { RetentionRows } from "../components/RetentionCard";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { toast, toastError } from "../components/Toasts";

export function OperatorRetentionCard({ id }: { id: string }) {
  const [view, setView] = useState<OrganisationRetention | null>(null);
  const [placing, setPlacing] = useState(false);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    const listed = await api.operator.retention.organisations();
    setView(listed.find((organisation) => organisation.id === id) ?? null);
  }, [id]);

  useEffect(() => {
    load().catch(toastError);
  }, [load]);

  const set = async (kind: RetentionKind, days: number) => {
    await api.operator.organisations.setRetention(id, kind, days);
    await load();
  };
  const clear = async (kind: RetentionKind) => {
    await api.operator.organisations.clearRetention(id, kind);
    await load();
  };
  const hold = async (held: boolean) => {
    setBusy(true);
    try {
      if (held) await api.operator.organisations.hold(id);
      else await api.operator.organisations.release(id);
      setPlacing(false);
      await load();
      toast(held ? "The organisation is under legal hold" : "The legal hold is lifted");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Data retention</h2>
      </div>
      {!view ? (
        <div className="loading">Loading…</div>
      ) : (
        <>
          <div className={`notice ${view.held ? "warn" : "info"}`}>
            <Icon name="lock" />
            <span>
              {view.held
                ? "Under legal hold: nothing of this organisation is deleted by age. SIP traces are not the organisation's, so they are still dropped by their own window."
                : "Not held. A legal hold stops every deletion by age for this organisation until you lift it."}
            </span>
          </div>
          {view.kinds.length === 0 ? (
            <span className="muted">No retention rule is set for any kind, so there is nothing to choose within.</span>
          ) : (
            <RetentionRows view={view} editable onSet={set} onClear={clear} />
          )}
          <div className="panel-foot">
            {view.held ? (
              <button className="btn" type="button" disabled={busy} onClick={() => void hold(false)}>
                Lift the legal hold
              </button>
            ) : (
              <button className="btn danger" type="button" disabled={busy} onClick={() => setPlacing(true)}>
                Place a legal hold
              </button>
            )}
          </div>
        </>
      )}
      {placing ? (
        <Confirm
          title="Place a legal hold?"
          message="Nothing of this organisation is deleted by age until you lift it: recorded audio and finished uploads stay however old. Calls it holds itself stay held either way."
          confirm="Place the hold"
          onConfirm={() => void hold(true)}
          onClose={() => setPlacing(false)}
        />
      ) : null}
    </div>
  );
}
