// Transcription: where a transcribed call's audio is streamed, and what crosses that address.
//
// **This page is mostly a disclosure, and that is deliberate.** One address and one secret are the whole
// of the setting; the rest of the screen says what configuring them means. Transcribing sends both
// parties' voices off the machine for as long as the call lasts, which is a materially bigger thing to
// agree to than writing a prompt — that sends one sentence an administrator typed, once.
//
// **The sentences are the server's and are printed as they stand.** They describe what the code actually
// sends (`routes::transcription::SENDS`), so a copy written here would be free to drift from it. The
// server sends them with the record for that reason: a page cannot show the host without them.
//
// Nothing here turns transcription on. A Transcribe step in a flow is the only thing that does, and a
// flow without one sends nothing anywhere — which is why this page says so rather than offering a switch.

import { useEffect, useState } from "react";

import { api } from "../api/client";
import type { TranscriberSettingsRead } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { Link } from "../router";
import {
  type TranscriberForm,
  blankTranscriberForm,
  formFor,
  transcriberProblem,
  transcriberSettings,
  transcriberWarning,
} from "../transcription";

export function Transcription() {
  const [read, setRead] = useState<TranscriberSettingsRead | null>(null);
  const [form, setForm] = useState<TranscriberForm>(blankTranscriberForm);
  const [saving, setSaving] = useState(false);
  const [removing, setRemoving] = useState(false);

  const load = async () => {
    try {
      const answer = await api.transcriber.get();
      setRead(answer);
      setForm(answer.transcriber ? formFor(answer.transcriber.endpoint) : blankTranscriberForm());
    } catch (error) {
      toastError(error);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  const stored = read?.transcriber ?? null;
  const hasStoredSecret = stored?.has_secret ?? false;
  const problem = transcriberProblem(form, hasStoredSecret);
  const warning = transcriberWarning(form, hasStoredSecret);

  const save = async () => {
    if (problem) return;
    setSaving(true);
    try {
      const answer = await api.transcriber.set(transcriberSettings(form));
      setRead(answer);
      setForm(answer.transcriber ? formFor(answer.transcriber.endpoint) : blankTranscriberForm());
      toast(stored ? "Transcriber saved" : "Transcriber set up");
    } catch (error) {
      toastError(error);
    } finally {
      setSaving(false);
    }
  };

  const remove = async () => {
    try {
      await api.transcriber.remove();
      setRemoving(false);
      await load();
      toast("Transcriber removed");
    } catch (error) {
      toastError(error);
    }
  };

  return (
    <>
      <Topbar
        title="Transcription"
        note={stored ? stored.host : read ? "Not set up" : undefined}
        actions={
          stored ? (
            <button className="button subtle" type="button" onClick={() => setRemoving(true)}>
              Remove
            </button>
          ) : undefined
        }
      />
      <div className="page stack">
        {/* The disclosure, first and before the form, so it is read before an address is typed rather
            than after. The server's own sentences. */}
        <div className="notice warn">
          <Icon name="warning" />
          <span>
            {read ? (
              <>
                On a call a flow transcribes, this service is sent <b>{read.sends}</b>
                {stored ? (
                  <>
                    {" "}
                    It goes to <span className="mono">{stored.host}</span>.
                  </>
                ) : null}
              </>
            ) : (
              "Reading what a transcribed call would send…"
            )}
          </span>
        </div>
        {read ? (
          <div className="notice info">
            <Icon name="warning" />
            <span>
              Asking for a summary sends <b>{read.summary_sends}</b> A flow&rsquo;s transcribe step is
              where that is asked for, per flow.
            </span>
          </div>
        ) : null}
        <div className="notice info">
          <Icon name="flows" />
          <span>
            Setting this up does not transcribe anything on its own. A call is transcribed only where the{" "}
            <Link to="/flows">flow</Link> it ran through has a transcribe step in it, and a flow without
            one sends nothing anywhere. There is no setting that turns transcription on for calls
            generally.
          </span>
        </div>
        <div className="card stack">
          <Field
            label="Address"
            hint="The WebSocket address the media engine streams a copy of the call's audio to: both parties, interleaved, so a transcript can say who said what. wss:// anywhere, or ws:// only to a loopback address written out."
          >
            <input
              type="text"
              value={form.endpoint}
              placeholder="wss://transcribe.example.com/calls"
              onChange={(event) => setForm({ ...form, endpoint: event.target.value })}
            />
          </Field>
          <Field
            label="Secret"
            hint={
              hasStoredSecret
                ? "Stored. Leave blank to keep it; type a new one to replace it. It cannot be read back."
                : "What the transcriber proves itself with when it posts a transcript back. It cannot be read back once saved."
            }
          >
            <input
              type="password"
              value={form.secret}
              autoComplete="new-password"
              placeholder={hasStoredSecret ? "Unchanged" : ""}
              onChange={(event) => setForm({ ...form, secret: event.target.value })}
            />
          </Field>
          {warning ? (
            <div className="notice warn">
              <Icon name="warning" />
              <span>{warning}</span>
            </div>
          ) : null}
          {problem ? <div className="field-error">{problem}</div> : null}
          <div className="row end">
            <button
              className="button primary"
              type="button"
              disabled={saving || problem !== null}
              onClick={() => void save()}
            >
              {stored ? "Save" : "Set up"}
            </button>
          </div>
        </div>
      </div>
      {removing ? (
        <Confirm
          title="Remove the transcriber?"
          confirm="Remove"
          onClose={() => setRemoving(false)}
          onConfirm={() => void remove()}
          message="Calls stop being transcribed: a flow's transcribe step takes its failed port and the call carries on as it would with the step removed. Transcripts already stored are kept."
        />
      ) : null}
    </>
  );
}
