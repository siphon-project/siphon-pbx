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
import { extensionsUsingFlow } from "../outboundFlows";
import { holds, missing, useAccess } from "../sections";

export function Flows() {
  const [flows, setFlows] = useState<FlowSummary[] | null>(null);
  const [creating, setCreating] = useState(false);
  // Which extensions run a flow of their own: read only where the viewer may list extensions, and left out
  // where not, since it is a note beside a flow and not something the page depends on.
  const [extensions, setExtensions] = useState<{ outbound_flow_id: string | null }[]>([]);
  // Which flow calls go out through is the organisation's setting, the settings section's.
  const mayChooseOutbound = holds(useAccess(), "settings");

  useEffect(() => {
    api.flows.list().then(setFlows, toastError);
    api.extensions.list().then(setExtensions, () => {});
  }, []);

  /** Choose the flow this organisation's outbound calls run, or take it away. */
  const chooseOutbound = async (id: string | null) => {
    try {
      await api.organisation.setOutboundFlow(id);
      // Which flow is the default is carried by the list, so read it again rather than keep a second copy.
      setFlows(await api.flows.list());
      toast(id ? "This flow is now the default for calls out" : "The organisation has no default flow for calls out");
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
                  <th style={{ width: 170 }}>Default</th>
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
                      <DefaultCell
                        flow={flow}
                        mayChooseOutbound={mayChooseOutbound}
                        extensionCount={extensionsUsingFlow(extensions, flow.id)}
                        onChoose={(on) => void chooseOutbound(on ? flow.id : null)}
                      />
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

/**
 * The Default column: an outbound flow's switch for being the organisation's default for calls out (an
 * extension may run an outbound flow of its own instead, and how many do is said beside a flow that is not the
 * default), and a marker on the inbound flow that takes the numbers no flow claims. The marker has no switch:
 * it follows from the Inbound block's catch-all setting in the live version.
 */
export function DefaultCell({
  flow,
  mayChooseOutbound,
  extensionCount,
  onChoose,
}: {
  flow: FlowSummary;
  mayChooseOutbound: boolean;
  extensionCount: number;
  onChoose: (on: boolean) => void;
}) {
  if (flow.direction === "inbound") {
    return flow.catch_all ? (
      <span
        className="pill ok"
        title="The default for numbers no flow claims. To change it, edit the Inbound block's catch-all setting and publish."
      >
        Default in
      </span>
    ) : (
      <span className="faint">—</span>
    );
  }
  const isDefault = flow.default_outbound;
  return (
    <span className="stack-tight" style={{ gap: 2 }}>
      {/* Anybody who may read flows sees which one it is; the switch below is the settings section's. */}
      {isDefault ? (
        <span className="pill ok" title="The organisation's default for calls out. An extension can run its own outbound flow instead.">
          Default out
        </span>
      ) : null}
      {mayChooseOutbound ? (
        <Switch
          on={isDefault}
          onChange={onChoose}
          label="The organisation's default for calls out. An extension can run its own outbound flow instead."
        />
      ) : isDefault ? null : (
        <span className="faint" title={missing("settings")}>
          —
        </span>
      )}
      {!isDefault && extensionCount > 0 ? (
        <span className="hint">{extensionCount === 1 ? "1 extension uses it" : `${extensionCount} extensions use it`}</span>
      ) : null}
    </span>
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
