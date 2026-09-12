import { type FormEvent, useState } from "react";
import { api } from "../api/client";
import type { Toggle } from "../api/types";
import { Field, Switch } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { refresh, useDirectory } from "../directory";
import { ago } from "../format";

export function Toggles() {
  const directory = useDirectory();
  const [adding, setAdding] = useState(false);
  const [renaming, setRenaming] = useState<Toggle | null>(null);
  const [removing, setRemoving] = useState<Toggle | null>(null);

  const flip = async (toggle: Toggle, on: boolean) => {
    try {
      await api.toggles.update(toggle.id, toggle.name, on);
      await refresh("toggles");
      toast(`${toggle.name} is ${on ? "on" : "off"}`);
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

  return (
    <>
      <Topbar
        title="Overrides"
        note={directory.loaded ? `${directory.toggles.filter((toggle) => toggle.on).length} of ${directory.toggles.length} on` : undefined}
        actions={
          <button className="btn primary" type="button" onClick={() => setAdding(true)}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            New override
          </button>
        }
      />
      <div className="page stack">
        <div className="notice info">
          <Icon name="toggle" />
          <span>
            An override is a switch you flip by hand, such as night service or an early close. An override block in a
            flow sends the call a different way while it is on.
          </span>
        </div>
        <div className="card" style={{ overflow: "hidden" }}>
          {!directory.loaded ? (
            <div className="loading">Loading…</div>
          ) : directory.toggles.length === 0 ? (
            <Empty title="No overrides yet">
              <span>Make one, then branch on it with an override block.</span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th style={{ width: 60 }} />
                  <th>Override</th>
                  <th style={{ width: 150 }}>State</th>
                  <th style={{ width: 160 }}>Changed</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {directory.toggles.map((toggle) => (
                  <tr key={toggle.id}>
                    <td>
                      <Switch on={toggle.on} label={toggle.name} onChange={(on) => void flip(toggle, on)} />
                    </td>
                    <td style={{ fontWeight: 500 }}>{toggle.name}</td>
                    <td>
                      {toggle.on ? (
                        <span className="pill live">
                          <span className="dot" style={{ background: "var(--accent)" }} />
                          on
                        </span>
                      ) : (
                        <span className="pill idle">off</span>
                      )}
                    </td>
                    <td className="faint">{ago(toggle.changed_at)}</td>
                    <td className="actions">
                      <button className="link" type="button" onClick={() => setRenaming(toggle)}>
                        Rename
                      </button>
                      <button className="link danger" style={{ marginLeft: 14 }} type="button" onClick={() => setRemoving(toggle)}>
                        Delete
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </div>
      {adding ? <ToggleForm onClose={() => setAdding(false)} /> : null}
      {renaming ? <ToggleForm toggle={renaming} onClose={() => setRenaming(null)} /> : null}
      {removing ? (
        <Confirm
          title={`Delete “${removing.name}”?`}
          message="A flow that branches on it keeps it."
          confirm="Delete"
          onConfirm={() => void remove(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </>
  );
}

function ToggleForm({ toggle, onClose }: { toggle?: Toggle; onClose: () => void }) {
  const [name, setName] = useState(toggle?.name ?? "");
  const [busy, setBusy] = useState(false);
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    try {
      if (toggle) await api.toggles.update(toggle.id, name, toggle.on);
      else await api.toggles.create(name, false);
      await refresh("toggles");
      onClose();
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };
  return (
    <Modal title={toggle ? "Rename override" : "New override"} onClose={onClose}>
      <form className="stack" onSubmit={submit}>
        <Field label="Name" hint="What it means when it is on, such as “Night service”.">
          <input className="input" value={name} onChange={(event) => setName(event.target.value)} autoFocus />
        </Field>
        <div className="panel-foot" style={{ marginTop: 4 }}>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy || !name.trim()}>
            Save
          </button>
        </div>
      </form>
    </Modal>
  );
}
