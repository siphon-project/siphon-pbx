import { type FormEvent, useEffect, useState } from "react";
import { api } from "../api/client";
import type { FlowDirection, FlowSummary } from "../api/types";
import { Field, Switch } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { claimed } from "../flow/model";
import { ago } from "../format";
import { navigate } from "../router";
import { holds, missing, useAccess } from "../sections";

export function Flows() {
  const [flows, setFlows] = useState<FlowSummary[] | null>(null);
  const [creating, setCreating] = useState(false);
  const [outbound, setOutbound] = useState<string | null>(null);
  // Which flow calls go out through is the organisation's setting, the settings section's.
  const mayChooseOutbound = holds(useAccess(), "settings");

  useEffect(() => {
    api.flows.list().then(setFlows, toastError);
    if (mayChooseOutbound) api.organisation.outboundFlow().then((state) => setOutbound(state.flow_id), toastError);
  }, [mayChooseOutbound]);

  /** Choose the flow this organisation's outbound calls run, or take it away. */
  const chooseOutbound = async (id: string | null) => {
    try {
      const state = await api.organisation.setOutboundFlow(id);
      setOutbound(state.flow_id);
      toast(id ? "Outbound calls run this flow" : "Outbound calls have no flow");
    } catch (error) {
      toastError(error);
    }
  };

  const live = flows?.filter((flow) => flow.live_version !== null).length ?? 0;
  return (
    <>
      <Topbar
        title="Flows"
        note={flows ? `${flows.length} flows · ${live} live` : undefined}
        actions={
          <button className="btn primary" type="button" onClick={() => setCreating(true)}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            New flow
          </button>
        }
      />
      <div className="page">
        <div className="card table-card">
          {flows === null ? (
            <div className="loading">Loading…</div>
          ) : flows.length === 0 ? (
            <Empty title="No flows yet">
              <span>A flow decides what happens to a call: hours, menus, who rings, voicemail.</span>
              <button className="btn primary" type="button" onClick={() => setCreating(true)}>
                Build the first one
              </button>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>Flow</th>
                  <th>Numbers</th>
                  <th style={{ width: 120 }}>Calls out</th>
                  <th style={{ width: 150 }}>Live</th>
                  <th style={{ width: 150 }}>Draft</th>
                  <th style={{ width: 130 }}>Edited</th>
                </tr>
              </thead>
              <tbody>
                {flows.map((flow) => (
                  <tr key={flow.id} className="clickable" onClick={() => navigate(`/flows/${flow.id}`)}>
                    <td style={{ fontWeight: 500 }}>
                      {flow.name}
                      {flow.direction === "outbound" ? <span className="pill idle" style={{ marginLeft: 8 }}>going out</span> : null}
                    </td>
                    <td className="mono muted">
                      {claimed(flow).length ? claimed(flow).join(", ") : <span className="faint">no numbers</span>}
                    </td>
                    <td onClick={(event) => event.stopPropagation()}>
                      {flow.direction === "outbound" && !mayChooseOutbound ? (
                        <span className="faint" title={missing("settings")}>
                          —
                        </span>
                      ) : flow.direction === "outbound" ? (
                        <Switch
                          on={outbound === flow.id}
                          onChange={(on) => void chooseOutbound(on ? flow.id : null)}
                          label="Calls go out through this flow"
                        />
                      ) : (
                        <span className="faint">—</span>
                      )}
                    </td>
                    <td>
                      {flow.live_version !== null ? (
                        <span className="pill ok">
                          <span className="dot" style={{ background: "var(--ok)" }} />v{flow.live_version} live
                        </span>
                      ) : (
                        <span className="pill idle">not published</span>
                      )}
                    </td>
                    <td>{flow.draft_changed ? <span className="pill warn">unpublished changes</span> : <span className="faint">same as v{flow.latest_version}</span>}</td>
                    <td className="faint">{ago(flow.updated_at)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </div>
      {creating ? <NewFlow onClose={() => setCreating(false)} /> : null}
    </>
  );
}

function NewFlow({ onClose }: { onClose: () => void }) {
  const [name, setName] = useState("");
  const [direction, setDirection] = useState<FlowDirection>("inbound");
  const [busy, setBusy] = useState(false);
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    try {
      const flow = await api.flows.create(name, direction);
      navigate(`/flows/${flow.id}`);
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };
  return (
    <Modal title="New flow" onClose={onClose}>
      <form className="stack" onSubmit={submit}>
        <Field label="Name">
          <input className="input" value={name} onChange={(event) => setName(event.target.value)} autoFocus placeholder="Main line" />
        </Field>
        <Field
          label="Calls"
          hint={
            direction === "inbound"
              ? "Calls arriving on one of your numbers. It starts with an inbound block cabled to a hang-up."
              : "Calls your people place, and calls an inbound flow diverts back out. It starts with an outbound block cabled to a hang-up."
          }
        >
          <select className="select" value={direction} onChange={(event) => setDirection(event.target.value as FlowDirection)}>
            <option value="inbound">Coming in</option>
            <option value="outbound">Going out</option>
          </select>
        </Field>
        <div className="panel-foot" style={{ marginTop: 4 }}>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy || !name.trim()}>
            Create and open
          </button>
        </div>
      </form>
    </Modal>
  );
}
