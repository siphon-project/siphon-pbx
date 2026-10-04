// The copilot's panel in the inspector: describe what the calls should do, and get a draft back with the
// checker's verdict and one call showing it working.
//
// Everything decided here is decided in `../copilot`, which is tested; this file is the rendering. In
// particular **no disclosure sentence is written in this file** — both come from the server, so the page
// cannot show the copilot without saying what using it sends, and the wording cannot drift from the code
// that sends it.
//
// **Applying a draft does not publish it.** It replaces the editor's unsaved flow, exactly as dragging a
// block in does, and it is saved through the same draft route and published with the same button. There is
// deliberately no "draft and publish".

import { useEffect, useState } from "react";

import { api } from "../api/client";
import type { CopilotAvailability, CopilotDraft } from "../api/types";
import { Icon } from "../components/Icon";
import { toastError } from "../components/Toasts";
import {
  blankCopilotForm,
  copilotProblem,
  copilotRequest,
  demonstrationSummary,
  draftVerdict,
  sendsFor,
} from "../copilot";
import type { Flow } from "../flow/model";

export function CopilotPanel({
  onApply,
  onShowIssue,
}: {
  onApply: (flow: Flow) => void;
  onShowIssue: () => void;
}) {
  const [availability, setAvailability] = useState<CopilotAvailability | null>(null);
  const [form, setForm] = useState(blankCopilotForm);
  const [drafting, setDrafting] = useState(false);
  const [draft, setDraft] = useState<CopilotDraft | null>(null);

  useEffect(() => {
    api.flows.copilot().then(setAvailability, toastError);
  }, []);

  if (!availability) return <div className="hint">Loading&#8230;</div>;

  const problem = copilotProblem(availability, form);
  const sends = sendsFor(availability, form);
  const verdict = draft ? draftVerdict(draft) : null;

  return (
    <div className="stack">
      <div className="stack-tight">
        <span className="section-title">Describe the calls</span>
        {availability.available ? null : (
          <div className="notice warn">
            <Icon name="warning" />
            <span>{availability.unavailable_because}</span>
          </div>
        )}
        <textarea
          rows={6}
          value={form.brief}
          disabled={!availability.available || drafting}
          placeholder="Calls to the main number should hear the welcome greeting, then ring reception, and go to voicemail if nobody answers. Outside office hours play the closed message and take a message."
          onChange={(event) => setForm({ ...form, brief: event.target.value })}
        />
        <label className="picker-row" style={{ paddingLeft: 0 }}>
          <input
            type="checkbox"
            checked={form.sharing === "the_flow_language_only"}
            disabled={drafting}
            onChange={(event) =>
              setForm({
                ...form,
                sharing: event.target.checked ? "the_flow_language_only" : "the_directory",
              })
            }
          />
          <span>Do not send this organisation&#8217;s extensions, prompts or numbers</span>
        </label>
      </div>

      {/* The disclosure, in the server's own words, beside the button that sends it. It changes with the
          checkbox above, because the two settings really do send different things. */}
      <div className="stack-tight">
        <span className="section-title">What leaves this PBX</span>
        <div className="notice warn">
          <Icon name="server" />
          <span>
            {availability.model ? (
              <>
                Drafting sends, to <strong>{availability.model.endpoint_host}</strong>, {sends}
              </>
            ) : (
              <>Drafting would send {sends}</>
            )}
          </span>
        </div>
        <div className="hint">
          The copilot asks the model at most {availability.attempts}{" "}
          {availability.attempts === 1 ? "time" : "times"}, checking each answer against the same
          validator the editor uses. Nothing is published: a draft replaces what is on the canvas, and
          you publish it yourself.
        </div>
      </div>

      <button
        type="button"
        className="btn primary"
        disabled={problem !== null || drafting}
        title={problem ?? undefined}
        onClick={() => {
          setDrafting(true);
          setDraft(null);
          api.flows.draft(copilotRequest(form)).then(
            (answer) => {
              setDraft(answer);
              setDrafting(false);
            },
            (error) => {
              toastError(error);
              setDrafting(false);
            },
          );
        }}
      >
        {drafting ? "Drafting…" : "Draft a flow"}
      </button>
      {problem && availability.available ? <div className="hint">{problem}</div> : null}

      {draft && verdict ? (
        <div className="stack-tight">
          <span className="section-title">The draft</span>
          <div className={`notice ${verdict.tone}`}>
            <Icon name={verdict.tone === "ok" ? "check" : "warning"} />
            <span>{verdict.headline}</span>
          </div>
          {verdict.guidance ? <div className="hint">{verdict.guidance}</div> : null}
          {/* The model's own words, as text. Never interpreted, and never styled as the product's. */}
          {draft.notes ? <p className="hint">{draft.notes}</p> : null}
          <div className="hint">{demonstrationSummary(draft)}</div>
          <button
            className="btn"
            type="button"
            onClick={() => {
              onApply(draft.flow);
              if (!verdict.publishable) onShowIssue();
            }}
          >
            Put this on the canvas
          </button>
          <div className="hint">
            It replaces what is drawn now. Undo brings the old one back, and nothing is published until
            you publish it.
          </div>
        </div>
      ) : null}
    </div>
  );
}
