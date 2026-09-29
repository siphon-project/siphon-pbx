import { useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { Me, Organisation, OrganisationMail, OrganisationSystem, VoiceBot } from "../api/types";
import { ChangePassword } from "../components/ChangePassword";
import { DiallingPlan } from "../components/DiallingPlan";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { MailServer } from "../components/MailServer";
import { Confirm } from "../components/Modal";
import { Topbar } from "../components/Page";
import { Passkeys } from "../components/Passkeys";
import { toast, toastError } from "../components/Toasts";
import { TwoStepSignIn } from "../components/TwoStepSignIn";
import { avatarTint, initials } from "../format";
import { describeInstanceDefault } from "../mail";
import { timeZones } from "../timezones";
import { useViewing, whyReadOnly } from "../view";
import {
  blankVoiceBotForm,
  endpointHost,
  type VoiceBotForm,
  voiceBotForm,
  voiceBotProblems,
  voiceBotSettings,
} from "../voiceBot";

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

            <VoiceBotCard />

            <MailCard />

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

          {/* No account panel for an operator acting as the organisation: a password, a second factor and
              passkeys all belong to a user, and every one of those calls is refused here. */}
          {me.user ? (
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
          ) : null}
        </div>
      </div>
      {changingPassword ? <ChangePassword change={api.changePassword} onClose={() => setChangingPassword(false)} /> : null}
      {twoStep ? <TwoStepSignIn secondFactor={api.secondFactor} onClose={() => setTwoStep(false)} /> : null}
      {managingPasskeys ? <Passkeys passkeys={api.passkeys} onClose={() => setManagingPasskeys(false)} /> : null}
    </>
  );
}

/**
 * Where the organisation's voice bot is.
 *
 * Two things this card has to be honest about, because nothing else in the product is:
 *   * **what leaves the machine** — the caller's audio and the block's instructions, which is a
 *     materially bigger disclosure than a prompt's text, and the host it goes to is shown as a fact read
 *     off the address rather than as a setting;
 *   * **that none of it is required** — a PBX with no bot configured is the normal state, and the voice
 *     blocks in a flow then take their unavailable output.
 */
function VoiceBotCard() {
  const [stored, setStored] = useState<VoiceBot | null | undefined>(undefined);
  const [form, setForm] = useState<VoiceBotForm>(blankVoiceBotForm());
  const [busy, setBusy] = useState(false);
  const [removing, setRemoving] = useState(false);

  const load = useCallback(async () => {
    try {
      const found = await api.voiceBot.get();
      setStored(found);
      setForm(voiceBotForm(found));
    } catch (error) {
      setStored(null);
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const problems = voiceBotProblems(form, stored?.has_secret ?? false);
  const readOnly = whyReadOnly(useViewing(), stored?.has_secret ?? false);
  const host = endpointHost(form.endpoint);

  const save = async () => {
    setBusy(true);
    try {
      const saved = await api.voiceBot.set(voiceBotSettings(form));
      setStored(saved);
      setForm(voiceBotForm(saved));
      toast("Voice bot saved");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  const remove = async () => {
    setBusy(true);
    try {
      await api.voiceBot.remove();
      setStored(null);
      setForm(blankVoiceBotForm());
      setRemoving(false);
      toast("Voice bot removed");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Voice bot</h2>
      </div>
      <div className="notice">
        <Icon name="bot" />
        <span>
          Optional. With one configured, a flow&rsquo;s voice blocks hand the caller&rsquo;s audio to it;
          without one they take their unavailable output.{" "}
          {host ? (
            <>
              Everything a caller says on such a call, and the block&rsquo;s instructions, go to{" "}
              <span className="mono">{host}</span>. Nothing else about the call does: not their number,
              not their name.
            </>
          ) : (
            <>
              The bot runs recognition, the model and the voice itself, so no keys of yours are sent to
              it.
            </>
          )}
        </span>
      </div>
      <Field
        label="Address"
        hint="What the media engine dials. wss://, or ws:// only to a loopback address — a caller's voice must not cross a network in clear text."
      >
        <input
          className="input mono"
          placeholder="wss://bot.example.com/stream"
          value={form.endpoint}
          onChange={(event) => setForm({ ...form, endpoint: event.target.value })}
        />
      </Field>
      <Field
        label={stored?.has_secret ? "Replace the secret" : "Secret"}
        hint={
          stored?.has_secret
            ? "Stored. It never comes back out, so leave this blank to keep it."
            : "The bot presents this when it reads a call's brief and reports what it made of the conversation. Give the same value to the bot."
        }
      >
        <input
          className="input mono"
          type="password"
          autoComplete="off"
          placeholder={stored?.has_secret ? "unchanged" : ""}
          value={form.secret}
          onChange={(event) => setForm({ ...form, secret: event.target.value })}
        />
      </Field>
      {readOnly ? (
        <div className="notice warn">
          <Icon name="warning" />
          <span>{readOnly}</span>
        </div>
      ) : problems.length ? (
        <div className="notice warn">
          <Icon name="warning" />
          <span>{problems[0]}</span>
        </div>
      ) : null}
      <div className="panel-foot">
        <button
          className="btn primary"
          type="button"
          disabled={busy || problems.length > 0 || readOnly !== null}
          title={readOnly ?? undefined}
          onClick={() => void save()}
        >
          {busy ? "Saving…" : "Save"}
        </button>
        {stored ? (
          <button className="btn" type="button" disabled={busy} onClick={() => setRemoving(true)}>
            Remove
          </button>
        ) : null}
      </div>
      {removing ? (
        <Confirm
          title="Remove the voice bot?"
          message="Flows that use a voice block keep it, and every call reaching one takes its unavailable output until a bot is configured again."
          confirm="Remove"
          onConfirm={() => void remove()}
          onClose={() => setRemoving(false)}
        />
      ) : null}
    </div>
  );
}

/**
 * The organisation's own mail server, which overrides the instance default, and which of the two its mail
 * leaves through, said plainly. To an operator acting as the organisation it follows the rule for every
 * record holding a secret: read-only while it holds a password, no password of theirs, no removing it and
 * no test, which would sign in and send as the organisation.
 */
function MailCard() {
  const [settings, setSettings] = useState<OrganisationMail | null>(null);
  const viewing = useViewing();

  const load = useCallback(async () => {
    try {
      setSettings(await api.mail.get());
    } catch (error) {
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const fallback = settings?.instance_default ?? null;
  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Email</h2>
      </div>
      {!settings ? (
        <div className="loading">Loading…</div>
      ) : (
        <>
          <div className={`notice ${settings.leaves_through ? "" : "warn"}`}>
            <Icon name={settings.leaves_through ? "mail" : "warning"} />
            <span>
              {settings.leaves_through === "organisation" && settings.own ? (
                <>
                  Mail from this organisation leaves through its own server,{" "}
                  <span className="mono">
                    {settings.own.host}:{settings.own.port}
                  </span>
                  , from <span className="mono">{settings.own.from_address}</span>.
                  {fallback ? " Remove it to use the instance default instead." : null}
                </>
              ) : settings.leaves_through === "instance" && fallback ? (
                <>
                  No server of its own: mail leaves through the instance default,{" "}
                  {describeInstanceDefault(fallback)}. Set one here to send from your own domain, so its
                  SPF and DKIM hold.
                </>
              ) : (
                <>No mail server is set up here or for the instance, so nothing can be emailed.</>
              )}
            </span>
          </div>
          <MailServer
            stored={settings.own}
            readOnly={whyReadOnly(viewing, settings.own?.has_password ?? false)}
            canSetPassword={viewing === null}
            canRemove={viewing === null}
            save={async (changed) => {
              await api.mail.set(changed);
              await load();
            }}
            remove={async () => {
              await api.mail.remove();
              await load();
            }}
            sendTest={api.mail.test}
            removeMessage={
              fallback
                ? "Mail from this organisation will leave through the instance default instead."
                : "Nothing will be emailed until a server is set up again."
            }
            testable={settings.leaves_through !== null && viewing === null}
          />
        </>
      )}
    </div>
  );
}
