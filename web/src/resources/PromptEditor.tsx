// A prompt's name, saved by Save. The Prompts page renames a prompt with it in a dialog; the flow
// editor's drawer shows the prompt's audio under the name, to replace it in place.

import { type FormEvent, type ReactNode, useId, useState } from "react";
import { api } from "../api/client";
import type { Prompt } from "../api/types";
import { Field } from "../components/Fields";
import { toastError } from "../components/Toasts";
import { refresh, remember } from "../directory";
import type { Frame } from "./frame";

export function PromptEditor({
  prompt,
  title,
  frame: Frame,
  onClose,
  children,
}: {
  prompt: Prompt;
  title: string;
  frame: Frame;
  onClose: () => void;
  /** Shown under the name, outside the form Save submits. */
  children?: ReactNode;
}) {
  const [name, setName] = useState(prompt.name);
  const [busy, setBusy] = useState(false);
  // Save sits in the frame's footer, outside the form, and submits it by its id.
  const form = useId();

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    try {
      const renamed = await api.prompts.rename(prompt.id, name);
      remember("prompts", renamed);
      await refresh("prompts");
      onClose();
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };

  return (
    <Frame
      title={title}
      onClose={onClose}
      footer={
        <>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" form={form} disabled={busy || !name.trim()}>
            Save
          </button>
        </>
      }
    >
      <form id={form} className="stack" onSubmit={submit}>
        <Field label="Name">
          <input className="input" value={name} onChange={(event) => setName(event.target.value)} autoFocus />
        </Field>
      </form>
      {children}
    </Frame>
  );
}
