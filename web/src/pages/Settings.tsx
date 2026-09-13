import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { Me, Organisation, SystemInfo } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { ago, avatarTint, initials } from "../format";
import { timeZones } from "../timezones";

export function Settings({ me, onSignedOut }: { me: Me; onSignedOut: () => void }) {
  const [organisation, setOrganisation] = useState<Organisation>(me.organisation);
  const [saved, setSaved] = useState<Organisation>(me.organisation);
  const [system, setSystem] = useState<SystemInfo | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    api.system().then(setSystem, toastError);
  }, []);

  const changed = organisation.name !== saved.name || organisation.time_zone !== saved.time_zone;

  const save = async () => {
    setBusy(true);
    try {
      const updated = await api.organisation.update(organisation);
      setSaved(updated);
      setOrganisation(updated);
      toast("Settings saved");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  const signOut = async () => {
    try {
      await api.signOut();
    } catch (error) {
      toastError(error);
    }
    onSignedOut();
  };

  return (
    <>
      <Topbar title="Settings" />
      <div className="page">
        <div className="split">
          <div className="stack">
            <div className="card panel stack">
              <div className="panel-head">
                <h2>Organisation</h2>
              </div>
              <Field label="Name">
                <input className="input" value={organisation.name} onChange={(event) => setOrganisation({ ...organisation, name: event.target.value })} />
              </Field>
              <Field label="Time zone" hint="New schedules start in this zone, and the simulator reads clock times in it.">
                <select className="select" value={organisation.time_zone} onChange={(event) => setOrganisation({ ...organisation, time_zone: event.target.value })}>
                  {timeZones(organisation.time_zone).map((zone) => (
                    <option key={zone} value={zone}>
                      {zone}
                    </option>
                  ))}
                </select>
              </Field>
              <div className="panel-foot">
                <button className="btn primary" type="button" disabled={!changed || busy} onClick={() => void save()}>
                  {busy ? "Saving…" : changed ? "Save changes" : "Saved"}
                </button>
              </div>
            </div>

            <div className="card panel stack">
              <div className="panel-head">
                <h2>Live calls</h2>
              </div>
              <div className="notice warn">
                <Icon name="warning" />
                <span>
                  {!system
                    ? "Checking…"
                    : !system.live_calls.configured
                      ? "This siphon-pbx takes no live calls: no siphon-sip control plane is configured. Flows are still validated, published, versioned and simulated against the same engine that runs live calls."
                      : !system.live_calls.connected
                        ? "Live calls are configured, but siphon-sip's control plane is not answering. Until it does, siphon-sip answers calls itself with 503."
                        : "Connected to siphon-sip's control plane. A call runs its flow's routing (schedules, overrides, variables) and ends; announcements, menus, ringing, queues and voicemail need media and ringing the connected siphon-sip cannot do yet, so a call reaching one ends with an error its trace explains."}
                </span>
              </div>
            </div>
          </div>

          <div className="stack">
            <div className="card panel stack">
              <div className="panel-head">
                <h2>You</h2>
              </div>
              <div className="row" style={{ gap: 10 }}>
                <span className="avatar" style={avatarTint(me.user.email)}>
                  {initials(me.user.name)}
                </span>
                <span className="stack-tight" style={{ gap: 0 }}>
                  <span style={{ fontWeight: 500 }}>{me.user.name}</span>
                  <span className="faint">{me.user.email}</span>
                </span>
              </div>
              <div className="panel-foot">
                <button className="btn" type="button" onClick={() => void signOut()}>
                  Sign out
                </button>
              </div>
            </div>

            <div className="card panel stack">
              <div className="panel-head">
                <h2>System</h2>
              </div>
              {system ? (
                <>
                  <dl className="review">
                    <dt>Release</dt>
                    <dd className="mono">{system.release}</dd>
                    <dt>Schema</dt>
                    <dd className="mono">{system.schema_version}</dd>
                  </dl>
                  <span className="section-title">Running instances</span>
                  <div className="stack-tight">
                    {system.instances.map((instance) => (
                      <div key={instance.id} className="list-row">
                        <Icon name="server" size={15} />
                        <span className="mono">{instance.release}</span>
                        <span className="faint">schema {instance.schema_version}</span>
                        <span className="faint" style={{ marginLeft: "auto" }}>
                          started {ago(instance.started_at)}
                        </span>
                      </div>
                    ))}
                  </div>
                  {system.instances.length > 1 ? (
                    <div className="notice info">
                      <Icon name="server" />
                      <span>More than one instance is running: an upgrade is in progress, or the PBX is running on several machines.</span>
                    </div>
                  ) : null}
                </>
              ) : (
                <span className="faint">Loading…</span>
              )}
            </div>
          </div>
        </div>
      </div>
    </>
  );
}
