import { useCallback, useEffect, useState } from "react";
import { CALLS_NOTICE, describeRules, ordered, warningFor, wouldRefuseYou } from "../access";
import { api } from "../api/client";
import type { AccessRule, Me, NewAccessRule, Organisation, OrganisationMail, OrganisationSystem } from "../api/types";
import { useBrand } from "../brand";
import { ChangePassword } from "../components/ChangePassword";
import { Confirm } from "../components/Modal";
import { DiallingPlan } from "../components/DiallingPlan";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { MailServer } from "../components/MailServer";
import { Topbar } from "../components/Page";
import { Passkeys } from "../components/Passkeys";
import { toast, toastError } from "../components/Toasts";
import { TransferDestinationsCard } from "../components/TransferDestinationsCard";
import { TwoStepSignIn } from "../components/TwoStepSignIn";
import { avatarTint, initials } from "../format";
import { type Locale, LOCALES, isLocale, t } from "../i18n";
import { describeInstanceDefault } from "../mail";
import { timeZones } from "../timezones";
import { unavailable, useViewing, whyReadOnly } from "../view";

export function Settings({ me, onDefaultLocale }: { me: Me; onDefaultLocale: (locale: Locale | null) => void }) {
  const [organisation, setOrganisation] = useState<Organisation>(me.organisation);
  const [saved, setSaved] = useState<Organisation>(me.organisation);
  const [system, setSystem] = useState<OrganisationSystem | null>(null);
  const [busy, setBusy] = useState(false);
  const [changingPassword, setChangingPassword] = useState(false);
  const [twoStep, setTwoStep] = useState(false);
  const [managingPasskeys, setManagingPasskeys] = useState(false);
  const brand = useBrand();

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
      <Topbar title="Settings" note={system && brand.show_release ? `${brand.product_name} ${system.release}` : undefined} />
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

            <DefaultLanguage current={me.default_locale} onSaved={onDefaultLocale} />

            <DiallingPlan />

            <MailCard />

            <AccessCard />

            <TransferDestinationsCard />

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
                      ? "This PBX takes no live calls: no call control is configured. Flows are still validated, published, versioned and simulated against the same engine that runs live calls."
                      : !system.live_calls.connected
                        ? "The call service is disconnected. New calls cannot run their flows until the connection is restored."
                        : "The call service is connected. Live flows support schedules, announcements, keypad menus, ringing extensions, queues and voicemail."}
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

/** The language the organisation's people see until they choose one. Saved as soon as it is picked, and
 *  the page follows it at once for anybody who has not chosen a language of their own. */
function DefaultLanguage({ current, onSaved }: { current: Locale | null; onSaved: (locale: Locale | null) => void }) {
  const [busy, setBusy] = useState(false);

  const choose = async (value: string) => {
    const locale = isLocale(value) ? value : null;
    setBusy(true);
    try {
      const saved = await api.organisation.setDefaultLocale(locale);
      onSaved(saved.locale);
      toast(t("settings.language.saved"));
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>{t("settings.language.title")}</h2>
      </div>
      <Field label={t("settings.language.label")} hint={t("settings.language.hint")}>
        <select className="select" value={current ?? ""} disabled={busy} onChange={(event) => void choose(event.target.value)}>
          <option value="">{t("settings.language.browser")}</option>
          {LOCALES.map((locale) => (
            <option key={locale} value={locale}>
              {t(`locale.name.${locale}`)}
            </option>
          ))}
        </select>
      </Field>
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

/** The organisation's own access rules: which addresses may use this web interface, call it and register its phones. */
function AccessCard() {
  const [rules, setRules] = useState<AccessRule[] | null>(null);
  const [draft, setDraft] = useState<NewAccessRule>({ action: "allow", network: "", note: "" });
  const [busy, setBusy] = useState(false);
  const [removing, setRemoving] = useState<AccessRule | null>(null);
  const viewing = useViewing();

  const load = useCallback(async () => {
    try {
      setRules(ordered(await api.access.list()));
    } catch (error) {
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const add = async () => {
    setBusy(true);
    try {
      await api.access.add({ ...draft, network: draft.network.trim(), note: draft.note.trim() });
      setDraft({ ...draft, network: "", note: "" });
      toast("Rule added");
      await load();
    } catch (error) {
      if (wouldRefuseYou(error)) toast("Not added: it would refuse the address you are using now. Allow that address first.", { error: true });
      else toastError(error);
    } finally {
      setBusy(false);
    }
  };

  const removeRule = async (rule: AccessRule) => {
    try {
      await api.access.remove(rule.id);
      toast("Rule removed");
      await load();
    } catch (error) {
      if (wouldRefuseYou(error)) toast("Not removed: without it the address you are using now would be refused.", { error: true });
      else toastError(error);
    }
  };

  const warning = rules ? warningFor(rules, draft.action) : null;
  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Access</h2>
      </div>
      <p className="muted" style={{ margin: 0 }}>
        Which addresses may use this organisation's web interface, call it and register its phones. A deny rule
        always wins. Once there is an allow rule, only the networks allowed may sign in, use the app, call or
        register. These rules apply to this organisation alone.
      </p>
      <div className="notice warn">
        <Icon name="warning" />
        <span>{CALLS_NOTICE}</span>
      </div>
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
                  <th />
                </tr>
              </thead>
              <tbody>
                {rules.map((rule) => (
                  <tr key={rule.id}>
                    <td>{rule.action === "allow" ? "Allow" : "Deny"}</td>
                    <td className="mono">{rule.network}</td>
                    <td className="muted">{rule.note}</td>
                    <td style={{ textAlign: "right" }}>
                      <button
                        className="btn small"
                        type="button"
                        aria-label={`Remove the rule for ${rule.network}`}
                        title="Remove"
                        onClick={() => setRemoving(rule)}
                        {...unavailable(viewing, "destructive")}
                      >
                        <Icon name="trash" />
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          ) : null}
          <div className="row" style={{ flexWrap: "wrap", alignItems: "flex-end" }}>
            <Field label="Rule">
              <select
                className="select"
                value={draft.action}
                onChange={(event) => setDraft({ ...draft, action: event.target.value === "deny" ? "deny" : "allow" })}
              >
                <option value="allow">Allow</option>
                <option value="deny">Deny</option>
              </select>
            </Field>
            <Field label="Network" hint="An address, or a network such as 192.0.2.0/24.">
              <input
                className="input mono"
                value={draft.network}
                placeholder="192.0.2.0/24"
                onChange={(event) => setDraft({ ...draft, network: event.target.value })}
              />
            </Field>
            <Field label="Note">
              <input className="input" value={draft.note} onChange={(event) => setDraft({ ...draft, note: event.target.value })} />
            </Field>
          </div>
          {warning ? (
            <div className="notice warn">
              <Icon name="warning" />
              <span>{warning}</span>
            </div>
          ) : null}
          <div className="panel-foot">
            <button className="btn primary" type="button" disabled={busy || draft.network.trim() === ""} onClick={() => void add()}>
              {busy ? "Adding…" : "Add rule"}
            </button>
          </div>
        </>
      )}
      {removing ? (
        <Confirm
          title={`Remove the rule for ${removing.network}?`}
          message={
            removing.action === "allow"
              ? "Addresses in it are refused once no allow rule names them, unless this was the last allow rule."
              : "Addresses in it may use this organisation again."
          }
          confirm="Remove"
          onConfirm={() => void removeRule(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </div>
  );
}
