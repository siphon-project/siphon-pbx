// Settings: signing in through the organisation's own identity provider (OpenID Connect). An administrator's
// card: the provider, which ways in the organisation allows, and how its groups map to permission groups.
// The client secret is write-only; the server fetches the provider's metadata before it stores anything and
// says why when it cannot.

import { useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { IdentityProviderState, PermissionGroup } from "../api/types";
import {
  type Draft,
  GROUPS_NOTE,
  WAYS_IN,
  changed,
  draftFrom,
  methodsNote,
  problem,
  providerConfigured,
  settingsFrom,
  waysIn,
} from "../identityProvider";
import { unavailable, useViewing } from "../view";
import { Field, SwitchRow } from "./Fields";
import { Icon } from "./Icon";
import { Confirm } from "./Modal";
import { toast, toastError } from "./Toasts";

export function IdentityProviderCard() {
  const [state, setState] = useState<IdentityProviderState | null>(null);
  const [groups, setGroups] = useState<PermissionGroup[]>([]);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [busy, setBusy] = useState(false);
  const [refusal, setRefusal] = useState<string | null>(null);
  const [removing, setRemoving] = useState(false);
  const viewing = useViewing();
  // Read during render, so it must not assume a browser: a server-side render has no window.
  const canCopy =
    typeof window !== "undefined" && window.isSecureContext && typeof navigator.clipboard?.writeText === "function";

  const load = useCallback(async () => {
    try {
      const [loaded, available] = await Promise.all([api.identityProvider.get(), api.permissionGroups.list()]);
      setState(loaded);
      setGroups(available);
      setDraft(draftFrom(loaded.identity_provider));
    } catch (error) {
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  if (!state || !draft) {
    return (
      <div className="card panel stack">
        <div className="panel-head">
          <h2>Identity provider</h2>
        </div>
        <div className="loading">Loading…</div>
      </div>
    );
  }

  const saved = state.identity_provider;
  const edit = (change: Partial<Draft>) => {
    setDraft({ ...draft, ...change });
    setRefusal(null);
  };
  const blocked = problem(draft);
  const note = methodsNote(waysIn(draft));

  const save = async () => {
    setBusy(true);
    setRefusal(null);
    try {
      const next = await api.identityProvider.set(settingsFrom(draft));
      setState(next);
      setDraft(draftFrom(next.identity_provider));
      toast("Identity provider saved");
    } catch (error) {
      // The server's own words: it fetches the provider's metadata first, and says why it could not.
      setRefusal(error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  };

  const remove = async () => {
    try {
      await api.identityProvider.remove();
      toast("Identity provider removed");
      await load();
    } catch (error) {
      toastError(error);
    }
  };

  const copy = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      toast("Copied");
    } catch (error) {
      toastError(error);
    }
  };

  const mapping = (index: number, change: Partial<Draft["mappings"][number]>) =>
    edit({ mappings: draft.mappings.map((row, at) => (at === index ? { ...row, ...change } : row)) });

  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Identity provider</h2>
        {saved ? <span className="pill ok">Configured</span> : null}
      </div>
      <p className="muted" style={{ margin: 0 }}>
        Let this organisation's people sign in with the account they already have at your identity provider (OpenID
        Connect). Register this PBX there as a client first, with the redirect addresses below.
      </p>
      <Field label="Redirect addresses" hint="Register each at your provider. There is one for each address this organisation answers on.">
        <div className="stack-tight">
          {state.redirect_uris.length === 0 ? <span className="faint">This organisation has no address yet.</span> : null}
          {state.redirect_uris.map((uri) => (
            <div className="row" key={uri}>
              <input className="input mono" readOnly value={uri} onFocus={(event) => event.currentTarget.select()} aria-label="Redirect address" />
              {canCopy ? (
                <button className="btn" type="button" onClick={() => void copy(uri)}>
                  Copy
                </button>
              ) : null}
            </div>
          ))}
        </div>
      </Field>
      <Field label="Issuer" hint="The address of your provider. It is asked for its metadata when you save.">
        <input
          className="input mono"
          value={draft.issuer}
          placeholder="https://idp.example.com"
          onChange={(event) => edit({ issuer: event.target.value })}
          spellCheck={false}
        />
      </Field>
      <Field label="Client ID">
        <input className="input mono" value={draft.clientId} onChange={(event) => edit({ clientId: event.target.value })} spellCheck={false} />
      </Field>
      <Field
        label="Client secret"
        hint={
          saved?.has_client_secret
            ? draft.removeSecret && !draft.secret
              ? "The stored secret is removed when you save: this PBX then signs in as a public client, with PKCE alone."
              : "A secret is set. It is never shown again; type one to replace it."
            : "Leave empty for a public client, which relies on PKCE alone."
        }
      >
        <input
          className="input mono"
          type="password"
          autoComplete="off"
          value={draft.secret}
          placeholder={saved?.has_client_secret ? "Set" : ""}
          onChange={(event) => edit({ secret: event.target.value })}
          {...unavailable(viewing, "secret")}
        />
      </Field>
      {saved?.has_client_secret && !draft.secret ? (
        <div>
          <button className="link" type="button" onClick={() => edit({ removeSecret: !draft.removeSecret })} {...unavailable(viewing, "secret")}>
            {draft.removeSecret ? "Keep the stored secret" : "Remove the stored secret"}
          </button>
        </div>
      ) : null}
      <Field label="Ways to sign in" hint="Each is its own switch. At least one stays on, and the provider switch needs an issuer and a client ID.">
        <div className="stack-tight">
          {WAYS_IN.map((way) => {
            const unconfigured = way.key === "oidc" && !providerConfigured(draft);
            return (
              <label className="row" key={way.key}>
                <input
                  type="checkbox"
                  checked={waysIn(draft)[way.key]}
                  disabled={unconfigured}
                  onChange={(event) => edit({ methods: { ...draft.methods, [way.key]: event.target.checked } })}
                />
                <span>{way.label}</span>
              </label>
            );
          })}
        </div>
      </Field>
      <div className={`notice ${note.tone}`} role={note.tone === "warn" ? "alert" : undefined}>
        <Icon name={note.tone === "warn" ? "warning" : "shield"} />
        <span>{note.text}</span>
      </div>
      <SwitchRow
        label="Create accounts at first sign-in"
        hint="Somebody the provider vouches for, with no account here, gets one as a member. Off: they are told to ask an administrator."
        on={draft.autoCreate}
        onChange={(autoCreate) => edit({ autoCreate })}
      />
      <Field label="Groups claim" hint="The claim of the ID token that lists a person's groups.">
        <input className="input mono" value={draft.groupsClaim} onChange={(event) => edit({ groupsClaim: event.target.value })} spellCheck={false} />
      </Field>
      <Field label="Administrators" hint="Groups at your provider whose members are administrators here. One to a line.">
        <textarea className="textarea mono" rows={2} value={draft.adminGroups} onChange={(event) => edit({ adminGroups: event.target.value })} spellCheck={false} />
      </Field>
      <div className="stack-tight">
        <span className="label">Group mappings</span>
        {draft.mappings.length === 0 ? <span className="faint">No group is mapped: the provider gives nobody a permission group.</span> : null}
        {draft.mappings.map((row, index) => (
          <div className="row" key={index} style={{ flexWrap: "wrap" }}>
            <input
              className="input mono"
              aria-label="Group at your provider"
              placeholder="Group at your provider"
              value={row.idp_group}
              onChange={(event) => mapping(index, { idp_group: event.target.value })}
              spellCheck={false}
            />
            <select
              className="select"
              aria-label="Permission group"
              value={row.permission_group_id}
              onChange={(event) => mapping(index, { permission_group_id: event.target.value })}
            >
              <option value="">Permission group…</option>
              {groups.map((group) => (
                <option key={group.id} value={group.id}>
                  {group.name}
                </option>
              ))}
            </select>
            <button
              className="btn small"
              type="button"
              aria-label="Remove this mapping"
              title="Remove"
              onClick={() => edit({ mappings: draft.mappings.filter((_, at) => at !== index) })}
            >
              <Icon name="trash" />
            </button>
          </div>
        ))}
        <div>
          <button className="btn small" type="button" onClick={() => edit({ mappings: [...draft.mappings, { idp_group: "", permission_group_id: "" }] })}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            Add a mapping
          </button>
        </div>
        <span className="hint">{GROUPS_NOTE}</span>
      </div>
      {refusal ? (
        <div className="notice crit" role="alert">
          <Icon name="warning" />
          <span>{refusal}</span>
        </div>
      ) : null}
      {blocked ? <span className="hint">{blocked}</span> : null}
      <div className="panel-foot">
        {saved ? (
          <button className="btn" type="button" onClick={() => setRemoving(true)} {...unavailable(viewing, "destructive")}>
            Remove
          </button>
        ) : null}
        <button
          className="btn primary"
          type="button"
          disabled={busy || blocked !== null || !changed(draft, saved)}
          onClick={() => void save()}
          {...unavailable(viewing, "secret")}
        >
          {busy ? "Saving…" : saved ? "Save" : "Set up"}
        </button>
      </div>
      {removing ? (
        <Confirm
          title="Remove the identity provider?"
          message="The sign-in page stops offering it. People linked to it stay linked, so putting the same provider back lets them in again; meanwhile anybody without a password here has no way in."
          confirm="Remove"
          onConfirm={() => void remove()}
          onClose={() => setRemoving(false)}
        />
      ) : null}
    </div>
  );
}
