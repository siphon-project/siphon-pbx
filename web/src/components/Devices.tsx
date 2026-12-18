import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { DeviceCredential, ExtensionRegistration, IssuedDeviceCredential } from "../api/types";
import { DEVICE_LIFETIMES, deviceRegistered, newDevice } from "../devices";
import { ago, until } from "../format";
import { Field } from "./Fields";
import { Icon } from "./Icon";
import { Confirm, Modal } from "./Modal";
import { toast, toastError } from "./Toasts";

/** The devices of one extension, each with a SIP username of its own, beside the extension's main password. */
export function Devices({
  number,
  registration,
  disabled,
}: {
  number: string;
  registration: ExtensionRegistration | undefined;
  /** Why issuing is unavailable, when it is. */
  disabled?: { disabled?: boolean; title?: string };
}) {
  const [devices, setDevices] = useState<DeviceCredential[] | null>(null);
  const [adding, setAdding] = useState(false);
  const [issued, setIssued] = useState<IssuedDeviceCredential | null>(null);
  const [revoking, setRevoking] = useState<DeviceCredential | null>(null);
  const load = useCallback(() => {
    api.credentials.devices.list(number).then(setDevices, toastError);
  }, [number]);
  useEffect(load, [load]);
  const revoke = async (device: DeviceCredential) => {
    try {
      await api.credentials.devices.revoke(number, device.id);
      toast(`${device.username} can no longer register`);
    } catch (error) {
      toastError(error);
    } finally {
      load();
    }
  };
  return (
    <div className="stack-tight">
      <span className="section-title">Devices</span>
      <DeviceList devices={devices} registration={registration} onRevoke={setRevoking} />
      <span>
        <button className="btn small" type="button" {...(disabled ?? {})} onClick={() => setAdding(true)}>
          <Icon name="plus" size={14} strokeWidth={1.6} />
          Add device
        </button>
      </span>
      {adding ? (
        <AddDevice
          number={number}
          onIssued={(credential) => {
            setAdding(false);
            setIssued(credential);
            load();
          }}
          onClose={() => setAdding(false)}
        />
      ) : null}
      {issued ? <IssuedDevice credential={issued} onClose={() => setIssued(null)} /> : null}
      {revoking ? (
        <Confirm
          title={`Revoke ${revoking.label ?? revoking.username}?`}
          message="That device can no longer register and is dropped at once. The extension's other devices and its main password keep working."
          confirm="Revoke"
          onConfirm={() => void revoke(revoking)}
          onClose={() => setRevoking(null)}
        />
      ) : null}
    </div>
  );
}

/** The list alone, so what it says of each device can be read without a server. */
export function DeviceList({
  devices,
  registration,
  onRevoke,
  now,
}: {
  devices: DeviceCredential[] | null;
  registration: ExtensionRegistration | undefined;
  onRevoke: (device: DeviceCredential) => void;
  now?: number;
}) {
  if (devices === null) return <span className="faint">Loading</span>;
  if (devices.length === 0) {
    return (
      <span className="muted">
        No devices. Each phone or app gets a password of its own here, so one lost is revoked alone.
      </span>
    );
  }
  return (
    <>
      {devices.map((device) => {
        const registered = deviceRegistered(device, registration);
        const expired = device.expires_at !== null && Date.parse(device.expires_at) <= (now ?? Date.now());
        return (
          <div key={device.id} className="card" style={{ padding: "10px 12px", boxShadow: "none" }}>
            <span className="row" style={{ gap: 12, alignItems: "center" }}>
              <span className="stack-tight" style={{ gap: 4, minWidth: 0 }}>
                <span style={{ fontWeight: 600 }}>{device.label ?? "Unnamed device"}</span>
                <span className="mono">{device.username}</span>
                <span className="row faint" style={{ gap: 12, fontSize: 12.5, flexWrap: "wrap" }}>
                  <span>issued {ago(device.issued_at, now)}</span>
                  <span>
                    {device.expires_at === null
                      ? "never expires"
                      : expired
                        ? "expired"
                        : `expires ${until(device.expires_at, now)}`}
                  </span>
                </span>
              </span>
              <span className="row" style={{ marginLeft: "auto", gap: 8, alignItems: "center" }}>
                {!device.current ? (
                  <span className="pill warn">needs a new password</span>
                ) : registered ? (
                  <span className="pill ok">registered</span>
                ) : (
                  <span className="pill idle">not registered</span>
                )}
                <button
                  className="link danger"
                  type="button"
                  aria-label={`Revoke ${device.username}`}
                  onClick={() => onRevoke(device)}
                >
                  Revoke
                </button>
              </span>
            </span>
          </div>
        );
      })}
    </>
  );
}

function AddDevice({
  number,
  onIssued,
  onClose,
}: {
  number: string;
  onIssued: (credential: IssuedDeviceCredential) => void;
  onClose: () => void;
}) {
  const [label, setLabel] = useState("");
  const [lifetime, setLifetime] = useState("never");
  const [busy, setBusy] = useState(false);
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    try {
      onIssued(await api.credentials.devices.issue(number, newDevice(label, lifetime)));
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };
  return (
    <Modal title={`Add a device to extension ${number}`} onClose={onClose} width={460}>
      <form className="stack" onSubmit={(event) => void submit(event)}>
        <Field label="Name" hint="What the device is called, such as Laptop or Reception phone. Optional.">
          <input
            className="input"
            value={label}
            maxLength={64}
            onChange={(event) => setLabel(event.target.value)}
            autoFocus
          />
        </Field>
        <Field label="Works for" hint="After that it is refused and the device drops off. It can be revoked sooner.">
          <select className="input" value={lifetime} onChange={(event) => setLifetime(event.target.value)}>
            {DEVICE_LIFETIMES.map((choice) => (
              <option key={choice.key} value={choice.key}>
                {choice.label}
              </option>
            ))}
          </select>
        </Field>
        <div className="panel-foot">
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy}>
            Add device
          </button>
        </div>
      </form>
    </Modal>
  );
}

/** The new device's password, shown here and nowhere else: closing it is the last time it is on screen. */
export function IssuedDevice({ credential, onClose }: { credential: IssuedDeviceCredential; onClose: () => void }) {
  const canCopy =
    typeof window !== "undefined" && window.isSecureContext && typeof navigator.clipboard?.writeText === "function";
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(credential.password);
      toast("Password copied");
    } catch (error) {
      toastError(error);
    }
  };
  return (
    <Modal title={`Device ${credential.username}`} onClose={onClose} width={500}>
      <div className="stack">
        <div className="notice info">
          <Icon name="lock" />
          <span>Enter this in the device now. The password is shown only here; if it is lost, revoke it and add another.</span>
        </div>
        <dl className="review">
          <dt>Username</dt>
          <dd className="mono">{credential.username}</dd>
          <dt>Password</dt>
          <dd>
            <span className="row">
              <input
                className="input mono"
                readOnly
                value={credential.password}
                onFocus={(event) => event.currentTarget.select()}
                aria-label="Password"
              />
              {canCopy ? (
                <button className="btn small" type="button" onClick={() => void copy()}>
                  Copy
                </button>
              ) : null}
            </span>
          </dd>
          <dt>SIP domain</dt>
          <dd className="mono">{credential.realm}</dd>
          <dt>Expires</dt>
          <dd>{credential.expires_at === null ? "never" : until(credential.expires_at)}</dd>
        </dl>
        <div className="panel-foot" style={{ marginTop: 4 }}>
          <button className="btn primary" type="button" onClick={onClose}>
            Done
          </button>
        </div>
      </div>
    </Modal>
  );
}
