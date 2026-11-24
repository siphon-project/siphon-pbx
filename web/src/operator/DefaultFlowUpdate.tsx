// Bringing the organisations that exist up to the flow new ones start with. Only an organisation whose flow
// is still exactly what was provisioned is changed, as a new published version it can roll back from; the
// operator sees the preview first and confirms. Nothing else ever does this.

import { useState } from "react";
import { api } from "../api/client";
import type { DefaultFlowStatus, DefaultFlowUpdate, OrganisationDefaultFlow } from "../api/types";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { toast, toastError } from "../components/Toasts";

/** The order the groups are shown in, with how each is titled and what it means. */
export const DEFAULT_FLOW_GROUPS: { status: DefaultFlowStatus; title: string; says: string }[] = [
  { status: "updated", title: "Updated", says: "Brought up to the current default as a new version." },
  { status: "would_update", title: "Will be updated", says: "Unchanged since it was provisioned." },
  {
    status: "edited",
    title: "Edited, not updated",
    says: "Changed since it was provisioned, or no longer the live flow. Left exactly as it is.",
  },
  {
    status: "no_provenance",
    title: "No provenance recorded",
    says: "Provisioned before provenance was kept, so it cannot be known whether it was edited. Left alone.",
  },
  { status: "refused", title: "Refused", says: "The current default does not fit this organisation. Left as it is." },
  { status: "up_to_date", title: "Up to date", says: "Already on the current default." },
];

/** The report, grouped; a group with nobody in it is not shown. */
export function groupDefaultFlows(update: DefaultFlowUpdate) {
  return DEFAULT_FLOW_GROUPS.map((group) => ({
    ...group,
    organisations: update.organisations.filter((entry) => entry.status === group.status),
  })).filter((group) => group.organisations.length > 0);
}

/** How many organisations the confirmed request would change. */
export function wouldUpdate(update: DefaultFlowUpdate): number {
  return update.organisations.filter((entry) => entry.status === "would_update").length;
}

function Row({ entry }: { entry: OrganisationDefaultFlow }) {
  return (
    <tr>
      <td>{entry.name}</td>
      <td className="muted">
        {entry.reason ?? (entry.published_version != null ? `Version ${entry.published_version} is live` : "")}
      </td>
    </tr>
  );
}

/** What a preview or a result says, group by group. */
export function DefaultFlowReport({ update }: { update: DefaultFlowUpdate }) {
  const groups = groupDefaultFlows(update);
  if (groups.length === 0) {
    return <span className="muted">No organisation has a default flow, so there is nothing to bring up to date.</span>;
  }
  return (
    <div className="stack">
      {groups.map((group) => (
        <div key={group.status} className="stack">
          <strong>
            {group.title} ({group.organisations.length})
          </strong>
          <span className="muted">{group.says}</span>
          <table className="table">
            <tbody>
              {group.organisations.map((entry) => (
                <Row key={`${entry.organisation}-${entry.flow ?? "none"}`} entry={entry} />
              ))}
            </tbody>
          </table>
        </div>
      ))}
    </div>
  );
}

/** The words of the confirmation, with the count the preview showed. */
export function confirmationMessage(count: number): string {
  return `${count} ${count === 1 ? "organisation" : "organisations"} will be updated to the current default flow. Each gets a new published version, so the organisation can roll back to the one before it from its flows. An organisation whose flow was edited is not touched.`;
}

export function DefaultFlowUpdateCard() {
  const [preview, setPreview] = useState<DefaultFlowUpdate | null>(null);
  const [result, setResult] = useState<DefaultFlowUpdate | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);

  const look = async () => {
    setBusy(true);
    setResult(null);
    try {
      setPreview(await api.operator.voiceBot.updateDefaultFlows(true));
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  const apply = async () => {
    setConfirming(false);
    setBusy(true);
    try {
      const done = await api.operator.voiceBot.updateDefaultFlows(false);
      setPreview(null);
      setResult(done);
      toast("Organisations were brought up to the current default flow");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  const shown = result ?? preview;
  const count = preview ? wouldUpdate(preview) : 0;

  return (
    <div className="card panel stack" style={{ maxWidth: 720 }}>
      <div className="panel-head">
        <h2>Bring organisations up to the current default flow</h2>
      </div>
      <div className="notice info">
        <Icon name="bot" />
        <span>
          Organisations that already exist keep the flow they have when the settings above change. This brings the
          ones whose default flow nobody edited up to the current one, as a new version they can roll back from.
          It runs only when you ask.
        </span>
      </div>
      {shown ? <DefaultFlowReport update={shown} /> : null}
      <div className="panel-foot">
        <button className="btn" type="button" disabled={busy} onClick={() => void look()}>
          {preview ? "Preview again" : "Preview"}
        </button>
        {preview && count > 0 ? (
          <button className="btn primary" type="button" disabled={busy} onClick={() => setConfirming(true)}>
            Update {count} {count === 1 ? "organisation" : "organisations"}
          </button>
        ) : null}
      </div>
      {confirming ? (
        <Confirm
          title="Update these organisations?"
          message={confirmationMessage(count)}
          confirm="Update"
          onConfirm={() => void apply()}
          onClose={() => setConfirming(false)}
        />
      ) : null}
    </div>
  );
}
