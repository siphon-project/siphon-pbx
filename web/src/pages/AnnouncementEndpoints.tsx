// Where an organisation keeps its announcement endpoints. An endpoint is an address a flow's remote
// announcement block asks for audio, once per call, with a POST that carries the call's context. The block
// names the endpoint by id, so renaming one here changes no flow.
//
// Three things this page is honest about:
//   * what leaves the machine: the call's identifier and, at the setting chosen, the organisation and who
//     called which number. The sentence for the chosen setting is the server's, printed as it stands;
//   * that every request is signed, and the signing secret is shown once, when it is made (on creation and
//     on rotation): it never comes back, so a stored one is shown as set. An endpoint that predates signing
//     has none and is not asked until one is made for it;
//   * that an endpoint on a private network is refused unless the operator allowed it. The operator's
//     policy is not shown here, so "Test" is how an administrator finds out what a call would meet.

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type {
  AnnouncementEndpoint,
  AnnouncementEndpointTest,
  AnnouncementEndpointWithSecret,
  ProvidedAnnouncementEndpoint,
  VoiceBotContextDescription,
  ViewInfo,
} from "../api/types";
import {
  type AnnouncementEndpointForm,
  endpointForm,
  endpointHost,
  endpointProblems,
  endpointSettings,
  mayAddEndpoints,
  needsSigningSecret,
  testSummary,
} from "../announcementEndpoint";
import { ContextPicker } from "../components/ContextPicker";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { SigningSecret } from "../components/SigningSecret";
import { toast, toastError } from "../components/Toasts";
import { refresh } from "../directory";
import { unavailable, useViewing, whyReadOnly } from "../view";

/** The outcome of a test of one endpoint: null while it is running. */
type Tried = AnnouncementEndpointTest | null;

export function AnnouncementEndpoints() {
  const [endpoints, setEndpoints] = useState<AnnouncementEndpoint[] | null>(null);
  const [editing, setEditing] = useState<{ stored: AnnouncementEndpoint | null } | null>(null);
  const [removing, setRemoving] = useState<AnnouncementEndpoint | null>(null);
  const [tests, setTests] = useState<Record<string, Tried>>({});
  // The signing secret of the endpoint just made or rotated: in memory only, until it is dismissed.
  const [shown, setShown] = useState<{ name: string; secret: string } | null>(null);
  const [rotating, setRotating] = useState<AnnouncementEndpoint | null>(null);
  // The endpoint the operator provides, if any. Its own read, so a failure to read it never hides the
  // organisation's own endpoints.
  const [provided, setProvided] = useState<ProvidedAnnouncementEndpoint | null>(null);
  const viewing = useViewing();

  const load = useCallback(async () => {
    try {
      setEndpoints(await api.announcementEndpoints.list());
    } catch (error) {
      setEndpoints([]);
      toastError(error);
    }
    try {
      setProvided(await api.providedAnnouncementEndpoint.get());
    } catch {
      setProvided(null);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  // The flow editor's endpoint picker reads the directory, so every write here refreshes that part of it
  // as well as this page's own list.
  const saved = async () => {
    await load();
    await refresh("announcementEndpoints", "providedAnnouncementEndpoint");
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

  const rotate = async (endpoint: AnnouncementEndpoint) => {
    try {
      const written = await api.announcementEndpoints.rotateSigningSecret(endpoint.id);
      setShown({ name: written.name, secret: written.signing_secret });
      await saved();
    } catch (error) {
      toastError(error);
    }
  };

  const test = async (endpoint: { id: string }) => {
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
  // The operator may let organisations use only the endpoint it provides. The server refuses an add then
  // (`organisation_endpoints_not_allowed`), so the button is held back with the reason rather than offered.
  const mayAdd = mayAddEndpoints(provided);

  return (
    <>
      <Topbar
        title="Announcement endpoints"
        note={loaded ? `${endpoints.length} ${endpoints.length === 1 ? "endpoint" : "endpoints"}` : undefined}
        actions={
          <button
            className="btn primary"
            type="button"
            onClick={() => setEditing({ stored: null })}
            disabled={!mayAdd}
            title={mayAdd ? undefined : NOT_ALLOWED}
          >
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
            answers with a WAV file or an Ogg Opus file; anything else, or no answer within five seconds, and the block takes
            its unavailable output.
            <br />
            <br />
            An address must be https. What the endpoint is told about each call is set per endpoint, and the
            sentence under that setting says exactly what it is. Every request is signed: it carries an{" "}
            <span className="mono">X-Siphon-Timestamp</span> and an{" "}
            <span className="mono">X-Siphon-Signature</span>, the HMAC-SHA256 of the timestamp, a dot and the
            exact body, which the endpoint checks with the signing secret. The secret is shown once, when
            the endpoint is added or a new one is made. An address on a private network is refused unless
            your provider allowed it: <b>Test</b> asks the endpoint once, the way a call would, and says
            what came back.
          </span>
        </div>
        {!mayAdd ? (
          <div className="notice info">
            <Icon name="speaker" />
            <span>{NOT_ALLOWED}</span>
          </div>
        ) : null}
        {provided ? (
          <ProvidedEndpoint
            provided={provided}
            tried={provided.id in tests ? tests[provided.id] : undefined}
            onTest={() => void test(provided)}
          />
        ) : null}
        {shown ? (
          <SigningSecret
            secret={shown.secret}
            what="announcement request"
            onDismiss={() => setShown(null)}
          />
        ) : null}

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
                  <th style={{ width: 130 }}>Signing secret</th>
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
                      viewing={viewing}
                      onTest={() => void test(endpoint)}
                      onRotate={() => (endpoint.has_signing_secret ? setRotating(endpoint) : void rotate(endpoint))}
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
        <EndpointEditor
          stored={editing.stored}
          onClose={() => setEditing(null)}
          onSaved={(made) => {
            if (made) setShown({ name: made.name, secret: made.signing_secret });
            void saved();
          }}
        />
      ) : null}
      {rotating ? (
        <Confirm
          title={`Make a new signing secret for “${rotating.name}”?`}
          message="The new secret is shown once. The endpoint must be given it: until then it rejects every request, because the old secret stops verifying, and a flow's block takes its unavailable output."
          confirm="Make a new secret"
          onConfirm={() => void rotate(rotating)}
          onClose={() => setRotating(null)}
        />
      ) : null}
      {removing ? (
        <Confirm
          title={`Remove “${removing.name}”?`}
          message="Its signing secret goes with it and cannot be brought back. A flow that names this endpoint is refused the removal, and the refusal says which flows do."
          confirm="Remove"
          onConfirm={() => void remove(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </>
  );
}

/** Said where adding is held back, and as the button's title. */
export const NOT_ALLOWED =
  "Your provider chose the endpoint below as the only one organisations use, so none can be added here. The endpoints listed further down keep working.";

/**
 * The endpoint the operator provides, read only: its name, and a Test that asks it once the way a call would.
 * Where it is and how it is signed are the operator's, so neither is shown. A block names it from the designer.
 */
export function ProvidedEndpoint({
  provided,
  tried,
  onTest,
}: {
  provided: ProvidedAnnouncementEndpoint;
  tried: Tried | undefined;
  onTest: () => void;
}) {
  const running = tried === null;
  return (
    <div className="card table-card">
      <table className="table">
        <thead>
          <tr>
            <th>Provided by the operator</th>
            <th />
          </tr>
        </thead>
        <tbody>
          <tr>
            <td style={{ fontWeight: 500 }}>
              {provided.name}{" "}
              <span className="pill" style={{ marginLeft: 6 }}>
                read only
              </span>
              <div className="faint" style={{ fontSize: 12, fontWeight: 400 }}>
                A remote announcement block can name it beside this organisation&rsquo;s own endpoints.
              </div>
            </td>
            <td className="actions">
              <button className="link" type="button" onClick={onTest} disabled={running}>
                {running ? "Testing…" : "Test"}
              </button>
            </td>
          </tr>
          {tried ? (
            <tr>
              <td colSpan={2} style={{ fontSize: 12.5 }}>
                <span className={tried.ok ? "pill ok" : "pill crit"}>{tried.ok ? "plays" : "does not play"}</span>{" "}
                {testSummary(tried)}
              </td>
            </tr>
          ) : null}
        </tbody>
      </table>
    </div>
  );
}

/** One row, and under it the outcome of the last test when there is one (undefined: never run). */
function EndpointRow({
  endpoint,
  tried,
  viewing,
  onTest,
  onRotate,
  onChange,
  onRemove,
}: {
  endpoint: AnnouncementEndpoint;
  tried: Tried | undefined;
  /** Acting as the organisation: a secret made here would still work afterwards, so it is theirs to make. */
  viewing: ViewInfo | null;
  onTest: () => void;
  onRotate: () => void;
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
        <td>
          {needsSigningSecret(endpoint) ? (
            <span
              className="pill crit"
              title="Not asked until a signing secret is made for it: a request is never sent unsigned."
            >
              needs one
            </span>
          ) : (
            <span className="pill ok">set</span>
          )}
        </td>
        <td>
          <span className="pill" title={endpoint.context_sends}>
            {endpoint.context}
          </span>
        </td>
        <td className="actions">
          <button className="link" type="button" onClick={onTest} disabled={running}>
            {running ? "Testing…" : "Test"}
          </button>
          <button
            className="link"
            style={{ marginLeft: 14 }}
            type="button"
            onClick={onRotate}
            {...unavailable(viewing, "secret")}
          >
            {needsSigningSecret(endpoint) ? "Make a secret" : "New secret"}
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

/** Add an endpoint, or change `stored`. Adding one makes its signing secret, which `onSaved` is given once. */
function EndpointEditor({
  stored,
  onClose,
  onSaved,
}: {
  stored: AnnouncementEndpoint | null;
  onClose: () => void;
  onSaved: (made: AnnouncementEndpointWithSecret | null) => void;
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
  // As for a voice bot's secret: an endpoint holding a signing secret cannot be moved by an operator acting as
  // the organisation, because the request it signs would go somewhere else. Adding one makes a secret, which
  // an operator acting as the organisation is not handed either.
  const readOnly = stored
    ? whyReadOnly(viewing, stored.has_signing_secret)
    : viewing
      ? "Not while acting as this organisation: adding an endpoint makes a signing secret, which is theirs to be given."
      : null;

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const settings = endpointSettings(form);
      const made = stored ? null : await api.announcementEndpoints.create(settings);
      const endpoint = made ?? (stored ? await api.announcementEndpoints.update(stored.id, settings) : null);
      if (!endpoint) return;
      toast(stored ? `“${endpoint.name}” saved` : `“${endpoint.name}” added`);
      onSaved(made);
      onClose();
    } catch (failure) {
      // A name already taken (409), an address the server refuses (422) or a secret an operator may not be given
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
