// Where an organisation keeps its announcement endpoints. An endpoint is an address a flow's remote
// announcement block asks for audio, once per call, with a POST that carries the call's context. The block
// names the endpoint by id, so renaming one here changes no flow.
//
// Three things this page is honest about:
//   * what leaves the machine: the call's identifier and, at the setting chosen, the organisation and who
//     called which number. The sentence for the chosen setting is the server's, printed as it stands;
//   * that the token is write-only: it goes in and never comes back, so a stored one is shown as set;
//   * that an endpoint on a private network is refused unless the operator allowed it. The operator's
//     policy is not shown here, so "Test" is how an administrator finds out what a call would meet.

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { AnnouncementEndpoint, AnnouncementEndpointTest, VoiceBotContextDescription } from "../api/types";
import {
  type AnnouncementEndpointForm,
  endpointForm,
  endpointHost,
  endpointProblems,
  endpointSettings,
  testSummary,
} from "../announcementEndpoint";
import { ContextPicker } from "../components/ContextPicker";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { refresh } from "../directory";
import { useViewing, whyReadOnly, whyUnavailable } from "../view";

/** The outcome of a test of one endpoint: null while it is running. */
type Tried = AnnouncementEndpointTest | null;

export function AnnouncementEndpoints() {
  const [endpoints, setEndpoints] = useState<AnnouncementEndpoint[] | null>(null);
  const [editing, setEditing] = useState<{ stored: AnnouncementEndpoint | null } | null>(null);
  const [removing, setRemoving] = useState<AnnouncementEndpoint | null>(null);
  const [tests, setTests] = useState<Record<string, Tried>>({});

  const load = useCallback(async () => {
    try {
      setEndpoints(await api.announcementEndpoints.list());
    } catch (error) {
      setEndpoints([]);
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  // The flow editor's endpoint picker reads the directory, so every write here refreshes that part of it
  // as well as this page's own list.
  const saved = async () => {
    await load();
    await refresh("announcementEndpoints");
  };

  const remove = async (endpoint: AnnouncementEndpoint) => {
    try {
      await api.announcementEndpoints.remove(endpoint.id);
      toast(`“${endpoint.name}” removed`);
      await saved();
    } catch (error) {
      // A flow that still names it is refused, and the server says which flows.
      toastError(error);
    }
  };

  const test = async (endpoint: AnnouncementEndpoint) => {
    setTests((current) => ({ ...current, [endpoint.id]: null }));
    try {
      const outcome = await api.announcementEndpoints.test(endpoint.id);
      setTests((current) => ({ ...current, [endpoint.id]: outcome }));
    } catch (error) {
      setTests((current) => {
        const { [endpoint.id]: _gone, ...rest } = current;
        return rest;
      });
      toastError(error);
    }
  };

  const loaded = endpoints !== null;

  return (
    <>
      <Topbar
        title="Announcement endpoints"
        note={loaded ? `${endpoints.length} ${endpoints.length === 1 ? "endpoint" : "endpoints"}` : undefined}
        actions={
          <button className="btn primary" type="button" onClick={() => setEditing({ stored: null })}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            Add an endpoint
          </button>
        }
      />
      <div className="page stack">
        <div className="notice info">
          <Icon name="speaker" />
          <span>
            Nothing here is required. A flow&rsquo;s remote announcement block asks one of these endpoints for
            the audio to play, once per call, with a POST that says which call it is for. The endpoint
            answers with a WAV file; anything else, or no answer within five seconds, and the block takes
            its unavailable output.
            <br />
            <br />
            An address must be https. What the endpoint is told about each call is set per endpoint, and the
            sentence under that setting says exactly what it is. A token, if the endpoint needs one, is
            sent as a bearer token and is never shown again once saved. An address on a private network is
            refused unless your provider allowed it: <b>Test</b> asks the endpoint once, the way a call
            would, and says what came back.
          </span>
        </div>

        <div className="card table-card">
          {!loaded ? (
            <div className="loading">Loading…</div>
          ) : endpoints.length === 0 ? (
            <Empty title="No announcement endpoints yet">
              <span>
                An endpoint has a name you pick it out by and an https address that answers with audio. A
                flow&rsquo;s remote announcement block names the endpoint, so a name that says what it plays
                is worth more than one that says where it runs.
              </span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>Endpoint</th>
                  <th style={{ width: 260 }}>Asked at</th>
                  <th style={{ width: 110 }}>Token</th>
                  <th style={{ width: 130 }}>Told about a call</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {endpoints.map((endpoint) => {
                  const tried = endpoint.id in tests ? tests[endpoint.id] : undefined;
                  return (
                    <EndpointRow
                      key={endpoint.id}
                      endpoint={endpoint}
                      tried={tried}
                      onTest={() => void test(endpoint)}
                      onChange={() => setEditing({ stored: endpoint })}
                      onRemove={() => setRemoving(endpoint)}
                    />
                  );
                })}
              </tbody>
            </table>
          )}
        </div>
      </div>
      {editing ? (
        <EndpointEditor stored={editing.stored} onClose={() => setEditing(null)} onSaved={() => void saved()} />
      ) : null}
      {removing ? (
        <Confirm
          title={`Remove “${removing.name}”?`}
          message="Its token goes with it and cannot be brought back. A flow that names this endpoint is refused the removal, and the refusal says which flows do."
          confirm="Remove"
          onConfirm={() => void remove(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </>
  );
}

/** One row, and under it the outcome of the last test when there is one (undefined: never run). */
function EndpointRow({
  endpoint,
  tried,
  onTest,
  onChange,
  onRemove,
}: {
  endpoint: AnnouncementEndpoint;
  tried: Tried | undefined;
  onTest: () => void;
  onChange: () => void;
  onRemove: () => void;
}) {
  const running = tried === null;
  return (
    <>
      <tr>
        <td style={{ fontWeight: 500 }}>{endpoint.name}</td>
        <td style={{ fontSize: 12 }}>
          <span className="mono faint">{endpointHost(endpoint.url) ?? endpoint.url}</span>
        </td>
        <td>{endpoint.has_token ? <span className="pill ok">set</span> : <span className="pill">none</span>}</td>
        <td>
          <span className="pill" title={endpoint.context_sends}>
            {endpoint.context}
          </span>
        </td>
        <td className="actions">
          <button className="link" type="button" onClick={onTest} disabled={running}>
            {running ? "Testing…" : "Test"}
          </button>
          <button className="link" style={{ marginLeft: 14 }} type="button" onClick={onChange}>
            Change
          </button>
          <button className="link danger" style={{ marginLeft: 14 }} type="button" onClick={onRemove}>
            Remove
          </button>
        </td>
      </tr>
      {tried ? (
        <tr>
          <td colSpan={5} style={{ fontSize: 12.5 }}>
            <span className={tried.ok ? "pill ok" : "pill crit"}>{tried.ok ? "plays" : "does not play"}</span>{" "}
            {testSummary(tried)}
          </td>
        </tr>
      ) : null}
    </>
  );
}

/** Add an endpoint, or change `stored`. The token is typed here and never shown back. */
function EndpointEditor({
  stored,
  onClose,
  onSaved,
}: {
  stored: AnnouncementEndpoint | null;
  onClose: () => void;
  onSaved: () => void;
}) {
  const [form, setForm] = useState<AnnouncementEndpointForm>(() => endpointForm(stored));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [contexts, setContexts] = useState<VoiceBotContextDescription[] | null>(null);
  useEffect(() => {
    let active = true;
    // The same catalogue a voice bot reads: one setting, one sentence for it, written in one place.
    api.voiceBots.contexts().then(
      (served) => {
        if (active) setContexts(served);
      },
      (failure) => toastError(failure),
    );
    return () => {
      active = false;
    };
  }, []);
  const update = (changes: Partial<AnnouncementEndpointForm>) => setForm((current) => ({ ...current, ...changes }));
  const problems = endpointProblems(form);
  const viewing = useViewing();
  const host = endpointHost(form.url);
  const storedHasToken = stored?.has_token ?? false;
  // As for a voice bot's secret: an endpoint holding a token cannot be moved by an operator acting as the
  // organisation, because moving it would send the token somewhere else.
  const readOnly = whyReadOnly(viewing, storedHasToken);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const settings = endpointSettings(form);
      const endpoint = stored
        ? await api.announcementEndpoints.update(stored.id, settings)
        : await api.announcementEndpoints.create(settings);
      toast(stored ? `“${endpoint.name}” saved` : `“${endpoint.name}” added`);
      onSaved();
      onClose();
    } catch (failure) {
      // A name already taken (409), an address the server refuses (422) or a token an operator may not set
      // is said here, and what was typed stays for another try.
      setError(failure instanceof Error ? failure.message : String(failure));
      setBusy(false);
    }
  };

  return (
    <Modal title={stored ? `Change “${stored.name}”` : "Add an endpoint"} onClose={onClose} width={560}>
      <form className="stack" onSubmit={submit}>
        {readOnly ? (
          <div className="notice warn">
            <Icon name="warning" />
            <span>{readOnly}</span>
          </div>
        ) : null}
        <Field label="Name" hint="What a flow's remote announcement block picks it out by. Renaming it later changes no flow.">
          <input
            className="input"
            value={form.name}
            onChange={(event) => update({ name: event.target.value })}
            autoFocus
          />
        </Field>
        <Field
          label="Address"
          hint={
            host ? (
              <>
                On every call that reaches a block naming this endpoint, a POST goes to{" "}
                <span className="mono">{host}</span>.
              </>
            ) : (
              "Where the audio is asked for. https only, with no user name or password in it."
            )
          }
        >
          <input
            className="input mono"
            placeholder="https://announcements.example.com/audio"
            value={form.url}
            onChange={(event) => update({ url: event.target.value })}
            spellCheck={false}
          />
        </Field>
        <Field
          label={storedHasToken ? "Replace the token" : "Token"}
          hint={
            viewing
              ? whyUnavailable("secret")
              : storedHasToken
                ? "Stored. It never comes back out, so leave this blank to keep it."
                : "Optional. Sent to the endpoint as a bearer token on every request."
          }
        >
          <input
            className="input mono"
            type="password"
            autoComplete="new-password"
            placeholder={storedHasToken ? "unchanged" : ""}
            value={form.token}
            onChange={(event) => update({ token: event.target.value })}
            disabled={viewing !== null}
          />
        </Field>
        {storedHasToken && viewing === null ? (
          <label className="row" style={{ gap: 8 }}>
            <input
              type="checkbox"
              checked={form.clearToken}
              disabled={form.token !== ""}
              onChange={(event) => update({ clearToken: event.target.checked })}
            />
            Remove the stored token
          </label>
        ) : null}
        <ContextPicker served={contexts} value={form.context} onChange={(context) => update({ context })} />
        {error ? (
          <div className="notice crit">
            <Icon name="warning" />
            <span>{error}</span>
          </div>
        ) : null}
        <div className="panel-foot" style={{ marginTop: 4, alignItems: "center" }}>
          <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
            {problems[0] ?? ""}
          </span>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy || problems.length > 0 || readOnly !== null}
            title={readOnly ?? undefined}
          >
            {busy ? "Saving…" : stored ? "Save" : "Add endpoint"}
          </button>
        </div>
      </form>
    </Modal>
  );
}
