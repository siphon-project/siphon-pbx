// An organisation's own access rules, as the operator sees them: read-only, with the one thing only the
// operator can do for an organisation that has shut itself out, which is clearing them.

import { useCallback, useEffect, useState } from "react";
import { describeRules, ordered } from "../access";
import { api } from "../api/client";
import type { AccessRule } from "../api/types";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { toast, toastError } from "../components/Toasts";

export function AccessCard({ id }: { id: string }) {
  const [rules, setRules] = useState<AccessRule[] | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    try {
      setRules(ordered(await api.operator.organisations.accessRules(id)));
    } catch (error) {
      toastError(error);
    }
  }, [id]);

  useEffect(() => {
    void load();
  }, [load]);

  const clear = async () => {
    setBusy(true);
    try {
      await api.operator.organisations.clearAccessRules(id);
      toast("Access rules cleared");
      await load();
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Access rules</h2>
      </div>
      <p className="muted" style={{ margin: 0 }}>
        The organisation's own rules about which addresses may use its web interface, call it and register its
        phones, set by its administrators. They apply to its addresses and its calls alone. Clearing them opens it
        to every address again, calls included.
      </p>
      {!rules ? (
        <div className="loading">Loading…</div>
      ) : (
        <>
          <div className="notice">
            <Icon name="shield" />
            <span>{describeRules(rules)}</span>
          </div>
          {rules.length > 0 ? (
            <table className="table">
              <thead>
                <tr>
                  <th>Rule</th>
                  <th>Network</th>
                  <th>Note</th>
                </tr>
              </thead>
              <tbody>
                {rules.map((rule) => (
                  <tr key={rule.id}>
                    <td>{rule.action === "allow" ? "Allow" : "Deny"}</td>
                    <td className="mono">{rule.network}</td>
                    <td className="muted">{rule.note}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          ) : null}
          <div className="panel-foot">
            <button className="btn" type="button" disabled={busy || rules.length === 0} onClick={() => setConfirming(true)}>
              Clear rules
            </button>
          </div>
        </>
      )}
      {confirming ? (
        <Confirm
          title="Clear every access rule?"
          message="The organisation's addresses will be open to every address again, as they were before it set any rules. Its administrators can add them again."
          confirm="Clear rules"
          onConfirm={() => void clear()}
          onClose={() => setConfirming(false)}
        />
      ) : null}
    </div>
  );
}
