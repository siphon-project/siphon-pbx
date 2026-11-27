// How an extension takes the calls placed to it: do-not-disturb, and where it forwards them. Beside them, whether
// the calls it places withhold its number, and whether it refuses anonymous callers. Used on the
// extension's page by an administrator and on the You page by whoever holds the extension, so there is one form.

import { useEffect, useState } from "react";
import type { CallForwarding, Extension } from "../api/types";
import { NO_ANSWER_SECONDS, formProblem, forwardingFromForm, targetProblem } from "../callHandling";
import { Field, NumberInput, SwitchRow } from "./Fields";

interface Form {
  always: string;
  busy: string;
  noAnswer: string;
  noAnswerSeconds: number | null;
}

function formOf(forwarding: CallForwarding): Form {
  return {
    always: forwarding.always ?? "",
    busy: forwarding.busy ?? "",
    noAnswer: forwarding.no_answer ?? "",
    noAnswerSeconds: forwarding.no_answer_seconds,
  };
}

export function CallsIn({
  extension,
  onDoNotDisturb,
  onWithholdCallerId,
  onRejectAnonymous,
  onForwarding,
}: {
  extension: Extension;
  onDoNotDisturb: (on: boolean) => void;
  onWithholdCallerId: (on: boolean) => void;
  onRejectAnonymous: (on: boolean) => void;
  onForwarding: (forwarding: CallForwarding) => void;
}) {
  const [form, setForm] = useState<Form>(formOf(extension.forwarding));
  // What the server holds is the truth: a save, or another session's, replaces what was typed.
  const held = JSON.stringify(extension.forwarding);
  // Keyed on the value, not the object, so a refresh that changed nothing does not discard what is being typed.
  useEffect(() => setForm(formOf(extension.forwarding)), [held]);
  const problem = formProblem(form);
  const sent = forwardingFromForm(form);
  const changed = JSON.stringify(sent) !== JSON.stringify(extension.forwarding);
  const targets: { key: "always" | "busy" | "noAnswer"; label: string; hint: string }[] = [
    { key: "always", label: "Always", hint: "Every call goes there and this phone is not rung." },
    { key: "busy", label: "When busy", hint: "A call that finds this phone on another call." },
    { key: "noAnswer", label: "On no answer", hint: "After the ring time below, and when the phone cannot be reached at all." },
  ];
  return (
    <div className="stack-tight">
      <span className="section-title">Calls out</span>
      <SwitchRow
        label="Withhold my number"
        hint="Calls placed from this extension are anonymous to whoever they reach, unless a call asks to be shown. Emergency calls always show it."
        on={extension.withhold_caller_id}
        onChange={onWithholdCallerId}
      />
      <span className="section-title">Calls in</span>
      <SwitchRow
        label="Reject anonymous callers"
        hint="A caller who withholds their number is refused (433) before anything rings or forwards. Calls through a ring group still reach the others in it."
        on={extension.reject_anonymous}
        onChange={onRejectAnonymous}
      />
      <SwitchRow
        label="Do not disturb"
        hint="Its phone is not rung. A caller who dials it goes to its mailbox. Forwards below are kept for when it is off."
        on={extension.do_not_disturb}
        onChange={onDoNotDisturb}
      />
      <div className="stack-tight">
        {targets.map(({ key, label, hint }) => (
          <Field key={key} label={`Forward ${label.toLowerCase()}`} hint={targetProblem(form[key]) ?? hint}>
            <input
              className="input mono"
              placeholder="Extension, or +15550188"
              aria-label={`Forward ${label.toLowerCase()} for extension ${extension.number}`}
              value={form[key]}
              onChange={(event) => setForm({ ...form, [key]: event.target.value })}
            />
          </Field>
        ))}
        <Field label="Ring time before no answer" hint={`${NO_ANSWER_SECONDS.min} to ${NO_ANSWER_SECONDS.max} seconds. Governs how long the phone rings when a no-answer forward is set.`}>
          <NumberInput
            value={form.noAnswerSeconds}
            min={NO_ANSWER_SECONDS.min}
            max={NO_ANSWER_SECONDS.max}
            suffix="seconds"
            onChange={(noAnswerSeconds) => setForm({ ...form, noAnswerSeconds })}
          />
        </Field>
        <span className="hint">
          A number outside needs its country code with a +, and goes out through the organisation's trunks; the caller
          is passed on with a diversion header naming this extension.
        </span>
        <div>
          <button
            type="button"
            className="btn small"
            disabled={!changed || problem !== null}
            title={problem ?? undefined}
            onClick={() => onForwarding(sent)}
          >
            Save forwards
          </button>
        </div>
      </div>
    </div>
  );
}
