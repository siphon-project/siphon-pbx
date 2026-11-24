// How long the organisation's data is kept: what the operator bounded, and the organisation's own value where
// the operator lets it choose. The same rows on the operator's page for one organisation, where every value is
// editable within the range and the legal hold is the operator's to place.

import { useState } from "react";
import type { OrganisationRetention, OrganisationRetentionKind } from "../api/types";
import { daysProblem, describeEffective, kindLabel } from "../retention";
import { NumberInput } from "./Fields";
import { Icon } from "./Icon";
import { toast, toastError } from "./Toasts";

export function RetentionRows({
  view,
  editable,
  onSet,
  onClear,
}: {
  view: OrganisationRetention;
  /** Whether every kind may be edited, whatever `may_change` says: the operator's own page. */
  editable: boolean;
  onSet: (kind: OrganisationRetentionKind["kind"], days: number) => Promise<void>;
  onClear: (kind: OrganisationRetentionKind["kind"]) => Promise<void>;
}) {
  return (
    <div className="stack">
      {view.kinds.map((entry) => (
        <RetentionRow key={entry.kind} entry={entry} editable={editable || entry.may_change} onSet={onSet} onClear={onClear} />
      ))}
    </div>
  );
}

function RetentionRow({
  entry,
  editable,
  onSet,
  onClear,
}: {
  entry: OrganisationRetentionKind;
  editable: boolean;
  onSet: (kind: OrganisationRetentionKind["kind"], days: number) => Promise<void>;
  onClear: (kind: OrganisationRetentionKind["kind"]) => Promise<void>;
}) {
  const shown = entry.effective.state === "days" ? entry.effective.days : entry.default_days;
  const [days, setDays] = useState<number | null>(entry.choice?.days ?? shown);
  const [busy, setBusy] = useState(false);
  const problem = daysProblem(days, entry.min_days, entry.max_days);
  const changed = days !== (entry.choice?.days ?? entry.default_days);

  const run = async (action: () => Promise<void>, done: string) => {
    setBusy(true);
    try {
      await action();
      toast(done);
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="stack-tight">
      <div className="row" style={{ justifyContent: "space-between", gap: 12 }}>
        <strong>{kindLabel(entry.kind)}</strong>
        <span className="muted">{describeEffective(entry.effective)}</span>
      </div>
      {editable ? (
        <div className="row" style={{ gap: 8, alignItems: "center" }}>
          <NumberInput value={days} onChange={setDays} min={entry.min_days} max={entry.max_days} suffix="days" />
          <button
            className="btn small primary"
            type="button"
            disabled={busy || problem !== null || !changed}
            onClick={() => days !== null && void run(() => onSet(entry.kind, days), `${kindLabel(entry.kind)} saved`)}
          >
            Save
          </button>
          {entry.choice ? (
            <button
              className="btn small"
              type="button"
              disabled={busy}
              onClick={() =>
                void run(async () => {
                  await onClear(entry.kind);
                  setDays(entry.default_days);
                }, `${kindLabel(entry.kind)} is back to the default`)
              }
            >
              Use the default ({entry.default_days})
            </button>
          ) : null}
          <span className="faint" style={{ fontSize: 12.5 }}>
            {problem ?? `Between ${entry.min_days} and ${entry.max_days} days.`}
          </span>
        </div>
      ) : (
        <span className="faint" style={{ fontSize: 12.5 }}>
          Set by the operator: between {entry.min_days} and {entry.max_days} days, the default is {entry.default_days}.
          {entry.choice?.set_by === "operator" ? ` The operator set ${entry.choice.days} for this organisation.` : ""}
        </span>
      )}
    </div>
  );
}

/** The organisation's own Retention card, on its Settings page. */
export function RetentionCard({
  view,
  onSet,
  onClear,
}: {
  view: OrganisationRetention | null;
  onSet: (kind: OrganisationRetentionKind["kind"], days: number) => Promise<void>;
  onClear: (kind: OrganisationRetentionKind["kind"]) => Promise<void>;
}) {
  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Data retention</h2>
      </div>
      {!view ? (
        <div className="loading">Loading…</div>
      ) : (
        <>
          {view.held ? (
            <div className="notice warn">
              <Icon name="lock" />
              <span>
                Your organisation is under legal hold. Nothing is deleted by age until the hold is lifted, whatever the
                values below say.
              </span>
            </div>
          ) : null}
          {view.kinds.length === 0 ? (
            <span className="muted">
              The operator has not bounded how long your data is kept. It is kept as the deployment is configured.
            </span>
          ) : (
            <RetentionRows view={view} editable={false} onSet={onSet} onClear={onClear} />
          )}
        </>
      )}
    </div>
  );
}
