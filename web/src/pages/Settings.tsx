import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { Me, Organisation, OrganisationSystem } from "../api/types";
import { ChangePassword } from "../components/ChangePassword";
import { DiallingPlan } from "../components/DiallingPlan";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Topbar } from "../components/Page";
import { Passkeys } from "../components/Passkeys";
import { toast, toastError } from "../components/Toasts";
import { TwoStepSignIn } from "../components/TwoStepSignIn";
import { avatarTint, initials } from "../format";
import { timeZones } from "../timezones";

export function Settings({ me }: { me: Me }) {
  const [organisation, setOrganisation] = useState<Organisation>(me.organisation);
  const [saved, setSaved] = useState<Organisation>(me.organisation);
  const [system, setSystem] = useState<OrganisationSystem | null>(null);
  const [busy, setBusy] = useState(false);
  const [changingPassword, setChangingPassword] = useState(false);
  const [twoStep, setTwoStep] = useState(false);
  const [managingPasskeys, setManagingPasskeys] = useState(false);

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

  return (
    <>
      <Topbar title="Settings" note={system ? `siphon-pbx ${system.release}` : undefined} />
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

            <DiallingPlan />

            <div className="card panel stack">
              <div className="panel-head">
                <h2>Live calls</h2>
              </div>
              <div className={`notice ${system?.live_calls.connected ? "ok" : "warn"}`}>
                <Icon name={system?.live_calls.connected ? "phone" : "warning"} />
                <span>
                  {!system
                    ? "Checking…"
                    : !system.live_calls.configured
                      ? "This siphon-pbx takes no live calls: no siphon-sip control plane is configured. Flows are still validated, published, versioned and simulated against the same engine that runs live calls."
                      : !system.live_calls.connected
                        ? "The call service is disconnected. New calls cannot run their flows until the connection is restored."
                        : "The call service is connected. Live flows support schedules, announcements, keypad menus, ringing extensions and voicemail. Live queue handling is not implemented in this PBX release; a call reaching a queue block ends with an error shown in its call trace."}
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
              <div className="row" style={{ flexWrap: "wrap" }}>
                <button className="btn" type="button" onClick={() => setChangingPassword(true)}>
                  <Icon name="key" />
                  Change password
                </button>
                <button className="btn" type="button" onClick={() => setTwoStep(true)}>
                  <Icon name="shield" />
                  Two-step sign-in
                </button>
                <button className="btn" type="button" onClick={() => setManagingPasskeys(true)}>
                  <Icon name="passkey" />
                  Passkeys
                </button>
              </div>
            </div>
          </div>
        </div>
      </div>
      {changingPassword ? <ChangePassword change={api.changePassword} onClose={() => setChangingPassword(false)} /> : null}
      {twoStep ? <TwoStepSignIn secondFactor={api.secondFactor} onClose={() => setTwoStep(false)} /> : null}
      {managingPasskeys ? <Passkeys passkeys={api.passkeys} onClose={() => setManagingPasskeys(false)} /> : null}
    </>
  );
}
