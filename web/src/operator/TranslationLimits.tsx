// How many calls may be translated at once: one cap for the deployment and one for each organisation, with what
// is in use beside each. Blank is no limit. Reached, a flow's Translate step takes its failed port and the
// call connects directly; a mid-call switch-on is refused with a reason. Every change is audited.

import { useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { TranslationLimits } from "../api/types";
import { Icon } from "../components/Icon";
import { toast, toastError } from "../components/Toasts";
import { Link } from "../router";
import { inUseNote, limitFromInput, limitLabel, limitToInput } from "../translationLimits";

/** One row of a cap: what it is now, what is typed, and a save that is offered only for a change that is valid. */
function CapRow({
  name,
  current,
  inUse,
  onSave,
}: {
  name: React.ReactNode;
  current: number | null;
  inUse: number;
  onSave: (value: number | null) => Promise<void>;
}) {
  const [text, setText] = useState(limitToInput(current));
  const [busy, setBusy] = useState(false);
  useEffect(() => setText(limitToInput(current)), [current]);
  const parsed = limitFromInput(text);
  const changed = parsed.ok && parsed.value !== current;
  return (
    <tr>
      <td>{name}</td>
      <td className="muted">{limitLabel(current)}</td>
      <td className="mono">{inUseNote(inUse, current)}</td>
      <td>
        <input
          className="input mono"
          style={{ width: 110 }}
          type="text"
          inputMode="numeric"
          value={text}
          placeholder="No limit"
          aria-label="Calls that may be translated at once"
          onChange={(event) => setText(event.target.value)}
        />
        {parsed.ok ? null : <span className="faint" style={{ marginLeft: 8, fontSize: 12.5 }}>{parsed.message}</span>}
      </td>
      <td style={{ textAlign: "right" }}>
        <button
          className="btn primary"
          type="button"
          disabled={busy || !changed}
          onClick={() => {
            if (!parsed.ok) return;
            setBusy(true);
            onSave(parsed.value).finally(() => setBusy(false));
          }}
        >
          Save
        </button>
      </td>
    </tr>
  );
}

/** The caps as they are, as a table: its own component so it can be read without a server. */
export function TranslationLimitsTable({
  limits,
  onSaveDeployment,
  onSaveOrganisation,
}: {
  limits: TranslationLimits;
  onSaveDeployment: (value: number | null) => Promise<void>;
  onSaveOrganisation: (id: string, value: number | null) => Promise<void>;
}) {
  return (
    <table className="table">
      <thead>
        <tr>
          <th>Applies to</th>
          <th>Limit</th>
          <th>Now</th>
          <th>Set to</th>
          <th />
        </tr>
      </thead>
      <tbody>
        <CapRow
          name={<b>Every organisation together</b>}
          current={limits.deployment.limit}
          inUse={limits.deployment.in_use}
          onSave={onSaveDeployment}
        />
        {limits.organisations.map((organisation) => (
          <CapRow
            key={organisation.id}
            name={<Link to={`/organisations/${organisation.id}`}>{organisation.name}</Link>}
            current={organisation.limit}
            inUse={organisation.in_use}
            onSave={(value) => onSaveOrganisation(organisation.id, value)}
          />
        ))}
      </tbody>
    </table>
  );
}

export function TranslationLimitsCard() {
  const [limits, setLimits] = useState<TranslationLimits | null>(null);

  const load = useCallback(async () => {
    try {
      setLimits(await api.operator.translationLimits.get());
    } catch (error) {
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const saved = (changed: TranslationLimits) => {
    setLimits(changed);
    toast("Limit saved");
  };

  return (
    <div className="card panel stack" style={{ maxWidth: 920 }}>
      <div className="panel-head">
        <h2>Calls translated at once</h2>
      </div>
      <div className="notice info">
        <Icon name="speech" />
        <span>
          Past a limit, a flow's Translate step takes its failed port and a switch-on during a call is refused, saying
          which limit; the call connects directly and is never left silent. An organisation's limit and the limit for
          every organisation together are both checked. Leave a field blank for no limit; 0 allows none.
        </span>
      </div>
      {limits ? (
        <TranslationLimitsTable
          limits={limits}
          onSaveDeployment={async (value) => {
            try {
              saved(await api.operator.translationLimits.setDeployment(value));
            } catch (error) {
              toastError(error);
            }
          }}
          onSaveOrganisation={async (id, value) => {
            try {
              saved(await api.operator.translationLimits.setOrganisation(id, value));
            } catch (error) {
              toastError(error);
            }
          }}
        />
      ) : (
        <div className="loading">Loading…</div>
      )}
    </div>
  );
}
