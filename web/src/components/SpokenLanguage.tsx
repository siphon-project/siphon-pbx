// Setting the language a person speaks on a call: one modal, used by the person for themself (the You page)
// and by an administrator for anybody (the Users page), so the two cannot ask for different things.
//
// Not the language the console speaks to them: that is the language switcher beside their account, and is one
// of the two the release has text for. This is a BCP 47 tag that a call between them and somebody who speaks
// another language will be translated from and into. Nothing translates a call yet, so saving it changes
// nothing about their calls today.

import { type FormEvent, useState } from "react";
import { Field } from "./Fields";
import { Modal } from "./Modal";
import { toast, toastError } from "./Toasts";
import { normaliseLanguageTag, spokenLanguageChoice, spokenLanguageProblem } from "../spokenLanguage";

export function SpokenLanguageModal({
  title,
  current,
  save,
  onClose,
}: {
  title: string;
  /** The tag stored now, or null while nobody has said. */
  current: string | null;
  /** Store the normalised tag, or null to clear it. */
  save: (tag: string | null) => Promise<unknown>;
  onClose: (changed: boolean) => void;
}) {
  const [text, setText] = useState(current ?? "");
  const [busy, setBusy] = useState(false);
  const problem = spokenLanguageProblem(text);
  const normalised = normaliseLanguageTag(text);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (problem) return;
    setBusy(true);
    try {
      await save(spokenLanguageChoice(text));
      toast(text.trim() === "" ? "Spoken language cleared" : "Spoken language saved");
      onClose(true);
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };

  return (
    <Modal title={title} onClose={() => onClose(false)}>
      <form className="stack" onSubmit={submit}>
        <Field
          label="Spoken language"
          hint="A language tag such as en, nl, zh-Hant, en-GB or es-419. It is the language spoken on a call, not the language the console shows. Leave it empty for none."
        >
          <input
            className="input mono"
            value={text}
            placeholder="en"
            autoCapitalize="none"
            spellCheck={false}
            onChange={(event) => setText(event.target.value)}
            autoFocus
          />
        </Field>
        {normalised !== null && normalised !== text.trim() ? (
          <span className="hint">
            Saved as <span className="mono">{normalised}</span>.
          </span>
        ) : null}
        <div className="panel-foot">
          <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
            {problem ?? ""}
          </span>
          <button className="btn" type="button" onClick={() => onClose(false)}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy || problem !== null}>
            Save
          </button>
        </div>
      </form>
    </Modal>
  );
}
