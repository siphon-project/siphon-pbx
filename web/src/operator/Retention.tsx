// How long the deployment keeps each kind of data. A kind with no rule is kept as it always was (the configured
// window for recorded audio and captured SIP, for ever for the rest); a kind with a rule is always a bounded
// range, and the organisations' values must lie within it. Only a kind a sweep enforces can be given a rule.
// The legal hold is placed per organisation, on the organisation's page.

import { useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { OperatorOrganisationRetention, RetentionKind, RetentionPolicyView } from "../api/types";
import { Link } from "../router";
import { NumberInput, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import {
  bytesOfGigabytes,
  draftProblem,
  draftsOf,
  gigabytesOf,
  kindLabel,
  policyOf,
  type RuleDraft,
} from "../retention";

export function RetentionPage() {
  const [view, setView] = useState<RetentionPolicyView | null>(null);
  const [drafts, setDrafts] = useState<Partial<Record<RetentionKind, RuleDraft>>>({});
  const [gigabytes, setGigabytes] = useState<number | null>(null);
  const [mailboxCap, setMailboxCap] = useState<number | null>(null);
  const [organisations, setOrganisations] = useState<OperatorOrganisationRetention[]>([]);
  const [busy, setBusy] = useState(false);

  const show = useCallback((loaded: RetentionPolicyView) => {
    setView(loaded);
    setDrafts(draftsOf(loaded));
    setGigabytes(gigabytesOf(loaded.limits.sip_traces_max_bytes));
    setMailboxCap(loaded.limits.voicemail_max_messages);
  }, []);

  useEffect(() => {
    let active = true;
    Promise.all([api.operator.retention.get(), api.operator.retention.organisations()]).then(
      ([loaded, listed]) => {
        if (!active) return;
        show(loaded);
        setOrganisations(listed);
      },
      (error) => {
        if (active) toastError(error);
      },
    );
    return () => {
      active = false;
    };
  }, [show]);

  const problems = (Object.entries(drafts) as [RetentionKind, RuleDraft][])
    .map(([kind, draft]) => draftProblem(kind, draft))
    .filter((problem): problem is string => problem !== null);

  const change = (kind: RetentionKind, changes: Partial<RuleDraft>) =>
    setDrafts((current) => (current[kind] ? { ...current, [kind]: { ...current[kind], ...changes } as RuleDraft } : current));

  const save = async () => {
    if (!view) return;
    setBusy(true);
    try {
      show(await api.operator.retention.set(policyOf(drafts, {
          voicemail_max_messages: mailboxCap,
          sip_traces_max_bytes: bytesOfGigabytes(gigabytes),
        })));
      setOrganisations(await api.operator.retention.organisations());
      toast("Retention saved");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <Topbar title="Retention" />
      <div className="page stack">
        {!view ? (
          <div className="loading">Loading…</div>
        ) : (
          <div className="card panel stack" style={{ maxWidth: 820 }}>
            <div className="panel-head">
              <h2>How long each kind of data is kept</h2>
            </div>
            <div className="notice info">
              <Icon name="clock" />
              <span>
                A kind with no rule is kept as it always was. A kind with a rule is deleted once older than its window,
                and an organisation's own value must lie between the minimum and the maximum. A day is 24 hours, and a
                whole organisation can be put under legal hold on its own page.
              </span>
            </div>
            {view.kinds.map((entry) => {
              const draft = drafts[entry.kind];
              if (!entry.swept || !draft) {
                return (
                  <div key={entry.kind} className="stack-tight">
                    <strong>{kindLabel(entry.kind)}</strong>
                    <span className="faint" style={{ fontSize: 12.5 }}>
                      Not available yet: this release does not delete it by age, so a rule for it would not be enforced.
                    </span>
                  </div>
                );
              }
              return (
                <div key={entry.kind} className="stack-tight">
                  <SwitchRow
                    label={kindLabel(entry.kind)}
                    hint={
                      draft.enabled
                        ? undefined
                        : entry.fallback_days !== null
                          ? `No rule: kept ${entry.fallback_days} days, as configured.`
                          : "No rule: kept for ever."
                    }
                    on={draft.enabled}
                    onChange={(on) => change(entry.kind, { enabled: on })}
                  />
                  {draft.enabled ? (
                    <div className="row" style={{ gap: 12, flexWrap: "wrap", alignItems: "center" }}>
                      <label className="row" style={{ gap: 6 }}>
                        Default
                        <NumberInput value={draft.default_days} onChange={(value) => change(entry.kind, { default_days: value })} min={1} suffix="days" />
                      </label>
                      <label className="row" style={{ gap: 6 }}>
                        Minimum
                        <NumberInput value={draft.min_days} onChange={(value) => change(entry.kind, { min_days: value })} min={1} suffix="days" />
                      </label>
                      <label className="row" style={{ gap: 6 }}>
                        Maximum
                        <NumberInput value={draft.max_days} onChange={(value) => change(entry.kind, { max_days: value })} min={1} suffix="days" />
                      </label>
                      {entry.kind === "sip_traces" ? (
                        <span className="faint" style={{ fontSize: 12.5 }}>
                          One store for every organisation: only you set it.
                        </span>
                      ) : (
                        <SwitchRow
                          label="Organisations may change it"
                          on={draft.organisations_may_change}
                          onChange={(on) => change(entry.kind, { organisations_may_change: on })}
                        />
                      )}
                    </div>
                  ) : null}
                  {entry.kind === "voicemail_heard" ? (
                    <label className="row" style={{ gap: 6 }}>
                      Messages per mailbox
                      <NumberInput value={mailboxCap} onChange={setMailboxCap} min={1} suffix="(empty is no limit; the oldest heard messages go first, never an unheard one)" />
                    </label>
                  ) : null}
                  {entry.kind === "sip_traces" ? (
                    <label className="row" style={{ gap: 6 }}>
                      Size limit
                      <NumberInput value={gigabytes} onChange={setGigabytes} min={1} suffix="GB (empty is no limit)" />
                    </label>
                  ) : null}
                </div>
              );
            })}
            <div className="panel-foot" style={{ alignItems: "center" }}>
              <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
                {problems[0] ?? ""}
              </span>
              <button className="btn primary" type="button" disabled={busy || problems.length > 0} onClick={() => void save()}>
                {busy ? "Saving…" : "Save"}
              </button>
            </div>
          </div>
        )}
        {organisations.length > 0 ? (
          <div className="card panel stack" style={{ maxWidth: 820 }}>
            <div className="panel-head">
              <h2>Organisations</h2>
            </div>
            <table className="table">
              <thead>
                <tr>
                  <th>Organisation</th>
                  <th>Legal hold</th>
                  <th>Own values</th>
                </tr>
              </thead>
              <tbody>
                {organisations.map((organisation) => (
                  <tr key={organisation.id}>
                    <td>
                      <Link to={`/organisations/${organisation.id}`}>{organisation.name}</Link>
                    </td>
                    <td>{organisation.held ? "Held" : "No"}</td>
                    <td>{organisation.kinds.filter((kind) => kind.choice !== null).length}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : null}
      </div>
    </>
  );
}
