// Getting audio into a prompt: uploading a new one, and replacing the audio of one that exists, a file
// that is not WAV converted in the browser first (audio.ts). The Prompts page uses them, and so does the
// flow editor's drawer, so a block gets a new prompt, or new audio for its prompt, without leaving the flow.

import { type ChangeEvent, type FormEvent, useEffect, useId, useRef, useState } from "react";
import { api } from "../api/client";
import type { Prompt } from "../api/types";
import { isWavFile, prepareUpload, withoutAudioExtension } from "../audio";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { toast, toastError } from "../components/Toasts";
import { refresh, remember } from "../directory";
import { duration } from "../format";
import type { Frame } from "./frame";

/** What the file pickers offer: any audio, and WAV files a system does not label as audio. */
export const AUDIO_FILES = "audio/*,.wav";

/** Uploads a new prompt from `file`, or, while there is none, from a file chosen in the form. */
export function PromptUpload({
  file: picked,
  frame: Frame,
  onClose,
  onUploaded,
}: {
  file: File | null;
  frame: Frame;
  onClose: () => void;
  /** Told of the prompt the upload made, before the form closes. */
  onUploaded?: (prompt: Prompt) => void;
}) {
  const [file, setFile] = useState(picked);
  const [name, setName] = useState(picked ? withoutAudioExtension(picked.name) : "");
  // Whether a file goes as it is or is converted here, once its first bytes have been read.
  const [sniffed, setSniffed] = useState<{ file: File; wav: boolean } | null>(null);
  const [stage, setStage] = useState<"converting" | "uploading" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const picker = useRef<HTMLInputElement | null>(null);
  // The actions sit in the frame's footer, outside the form, and submit it by its id.
  const form = useId();
  const wav = sniffed?.file === file ? sniffed.wav : null;
  const busy = stage !== null;

  useEffect(() => {
    if (!file) return;
    let current = true;
    isWavFile(file).then(
      (result) => {
        if (current) setSniffed({ file, wav: result });
      },
      // A file that cannot be read fails again on upload, which shows why; until then there is nothing to say.
      () => undefined,
    );
    return () => {
      current = false;
    };
  }, [file]);

  const pickFile = (event: ChangeEvent<HTMLInputElement>) => {
    const next = event.target.files?.[0];
    event.target.value = "";
    if (!next) return;
    // A name still as suggested follows the new file; one typed in is kept.
    if (name === (file ? withoutAudioExtension(file.name) : "")) setName(withoutAudioExtension(next.name));
    setFile(next);
    setError(null);
  };

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (!file) return;
    setError(null);
    setStage(wav === false ? "converting" : "uploading");
    try {
      const prepared = await prepareUpload(file);
      setStage("uploading");
      const prompt = await api.prompts.upload(name, prepared);
      remember("prompts", prompt);
      await refresh("prompts");
      toast(`“${prompt.name}” uploaded, ${duration(prompt.duration_ms)}`);
      onUploaded?.(prompt);
      onClose();
    } catch (failure) {
      // The form stays open with the reason in it, so another file can be chosen right here.
      setError(failure instanceof Error ? failure.message : String(failure));
      setStage(null);
    }
  };

  return (
    <Frame
      title="Upload a prompt"
      onClose={onClose}
      footer={
        <>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" form={form} disabled={busy || !file || !name.trim()}>
            {stage === "converting" ? "Converting…" : stage === "uploading" ? "Uploading…" : "Upload"}
          </button>
        </>
      }
    >
      <form id={form} className="stack" onSubmit={submit}>
        <div className="field">
          <span className="label">File</span>
          <div className="row">
            {file ? (
              <>
                <span style={{ fontWeight: 500, minWidth: 0, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
                  {file.name}
                </span>
                <span className="mono faint" style={{ flex: "none", fontSize: 12 }}>
                  {(file.size / 1024).toFixed(0)} kB
                </span>
              </>
            ) : (
              <span className="faint">No file chosen yet</span>
            )}
            <input ref={picker} type="file" accept={AUDIO_FILES} onChange={pickFile} className="sr-only" />
            <button
              className="btn small"
              type="button"
              style={{ marginLeft: "auto", flex: "none" }}
              disabled={busy}
              onClick={() => picker.current?.click()}
            >
              {file ? "Choose another file" : "Choose a file"}
            </button>
          </div>
          {wav === null ? null : (
            <span className="hint">
              {wav ? "WAV, sent as it is and converted on the server." : "Converted to 16 kHz mono WAV in this browser before it is sent."}
            </span>
          )}
        </div>
        <Field label="Name">
          <input className="input" value={name} onChange={(event) => setName(event.target.value)} autoFocus />
        </Field>
        {error ? (
          <div className="notice crit">
            <Icon name="warning" />
            {error}
          </div>
        ) : null}
      </form>
    </Frame>
  );
}

/** Asks before `file` becomes the audio of `prompt`. */
export function ReplaceAudio({
  prompt,
  file,
  onConfirm,
  onClose,
}: {
  prompt: Prompt;
  file: File;
  onConfirm: () => void;
  onClose: () => void;
}) {
  return (
    <Confirm
      title={`Replace the audio of “${prompt.name}”?`}
      message={`“${file.name}” becomes its audio. Every flow, queue and voicemail box that plays “${prompt.name}” will play the new audio.`}
      confirm="Replace audio"
      onConfirm={onConfirm}
      onClose={onClose}
    />
  );
}

/**
 * Makes `file` the audio of `prompt`, converted as an upload is. The prompt keeps its id and name, so
 * whatever plays it plays the new audio. Says how long it is now, or what went wrong.
 */
export async function replacePromptAudio(prompt: Prompt, file: File): Promise<void> {
  try {
    const prepared = await prepareUpload(file);
    const replaced = await api.prompts.replaceAudio(prompt.id, prepared);
    remember("prompts", replaced);
    await refresh("prompts");
    toast(`“${replaced.name}” replaced, now ${duration(replaced.duration_ms)}`);
  } catch (error) {
    toastError(error);
  }
}

/** A prompt's audio: how long it is, and replacing it in place. */
export function PromptAudio({ prompt }: { prompt: Prompt }) {
  const picker = useRef<HTMLInputElement | null>(null);
  const [picked, setPicked] = useState<File | null>(null);
  const [replacing, setReplacing] = useState(false);

  const pick = (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    if (file) setPicked(file);
    event.target.value = "";
  };

  const replace = async (file: File) => {
    setReplacing(true);
    await replacePromptAudio(prompt, file);
    setReplacing(false);
  };

  return (
    <div className="field">
      <span className="label">Audio</span>
      <div className="row">
        <span className="mono">{duration(prompt.duration_ms)}</span>
        <input ref={picker} type="file" accept={AUDIO_FILES} onChange={pick} className="sr-only" />
        <button
          className="btn small"
          type="button"
          style={{ marginLeft: "auto", flex: "none" }}
          disabled={replacing}
          onClick={() => picker.current?.click()}
        >
          <Icon name="upload" size={13} strokeWidth={1.8} />
          {replacing ? "Replacing…" : "Replace audio"}
        </button>
      </div>
      <span className="hint">The prompt keeps its name, so every flow, queue and voicemail box that plays it plays the new audio.</span>
      {picked ? (
        <ReplaceAudio prompt={prompt} file={picked} onConfirm={() => void replace(picked)} onClose={() => setPicked(null)} />
      ) : null}
    </div>
  );
}
