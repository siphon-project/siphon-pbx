// Overrides at a glance: which are set to override, the flows each is used in, and a switch to flip
// it. An override is made by adding an override block to a flow, and renamed in the flow editor.

import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { FlowUse, Toggle } from "../api/types";
import { Switch } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { OverrideState } from "../components/OverrideState";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { refresh, useDirectory } from "../directory";
import { ago } from "../format";
import { flipOverride } from "../overrides";
import { Link } from "../router";

export function Toggles() {
  const directory = useDirectory();
  const [removing, setRemoving] = useState<Toggle | null>(null);

  // The flows an override is used in change whenever a flow is saved, so overrides loaded earlier are
  // read again on opening the page. A directory still loading brings them fresh anyway.
  useEffect(() => {
    if (directory.loaded) void refresh("toggles");
  }, []);

  const flip = async (toggle: Toggle, on: boolean) => {
    try {
      await flipOverride(toggle, on);
    } catch (error) {
      toastError(error);
    }
  };

  const remove = async (toggle: Toggle) => {
    try {
      await api.toggles.remove(toggle.id);
      await refresh("toggles");
      toast(`“${toggle.name}” deleted`);
    } catch (error) {
      toastError(error);
    }
  };

  const overridden = directory.toggles.filter((toggle) => toggle.on).length;
  return (
    <>
      <Topbar
        title="Overrides"
        note={directory.loaded ? `${overridden} of ${directory.toggles.length} set to override` : undefined}
      />
      <div className="page stack">
        <div className="notice info">
          <Icon name="toggle" />
          <span>
            An override is a switch you flip by hand, such as night service or an early close. Adding an override block to
            a flow makes one. Flip it here or in the flow editor: while it is set to override, every flow that uses it sends
            new calls the override way at once, without publishing.
          </span>
        </div>
        <div className="card" style={{ overflow: "hidden" }}>
          {!directory.loaded ? (
            <div className="loading">Loading…</div>
          ) : directory.toggles.length === 0 ? (
            <Empty title="No overrides yet">
              <span>Add an override block to a flow and its override shows up here, ready to flip.</span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th style={{ width: 60 }} />
                  <th>Override</th>
                  <th style={{ width: 130 }}>State</th>
                  <th>Used in</th>
                  <th style={{ width: 150 }}>Changed</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {directory.toggles.map((toggle) => (
                  <tr key={toggle.id}>
                    <td>
                      <Switch on={toggle.on} label={`Set ${toggle.name} to override`} onChange={(on) => void flip(toggle, on)} />
                    </td>
                    <td style={{ fontWeight: 500 }}>{toggle.name}</td>
                    <td>
                      <OverrideState on={toggle.on} />
                    </td>
                    <td>
                      <UsedIn uses={toggle.used_in} />
                    </td>
                    <td className="faint">{ago(toggle.changed_at)}</td>
                    <td className="actions">
                      {toggle.used_in.length === 0 ? (
                        <button className="link danger" type="button" onClick={() => setRemoving(toggle)}>
                          Delete
                        </button>
                      ) : null}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </div>
      {removing ? (
        <Confirm
          title={`Delete “${removing.name}”?`}
          message="No flow uses it any more, so no call notices."
          confirm="Delete"
          onConfirm={() => void remove(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </>
  );
}

/** The flows an override is used in, each a link, marked where only the draft or only the live version uses it. */
function UsedIn({ uses }: { uses: FlowUse[] }) {
  if (uses.length === 0) return <span className="faint">no flow</span>;
  return (
    <span>
      {uses.map((use, index) => (
        <span key={use.flow_id}>
          {index > 0 ? ", " : null}
          <Link to={`/flows/${use.flow_id}`}>{use.flow}</Link>
          {use.draft && !use.live ? <span className="faint"> · draft only</span> : null}
          {use.live && !use.draft ? <span className="faint"> · live version only</span> : null}
        </span>
      ))}
    </span>
  );
}
