import { type ChangeEvent, type FormEvent, useRef, useState } from "react";
import { api } from "../api/client";
import type { Prompt } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { refresh, useDirectory } from "../directory";
import { duration } from "../format";

export function Prompts() {
  const directory = useDirectory();
  const [uploading, setUploading] = useState<File | null>(null);
  const [renaming, setRenaming] = useState<Prompt | null>(null);
  const [removing, setRemoving] = useState<Prompt | null>(null);
  const [replacing, setReplacing] = useState<{ prompt: Prompt; file: File } | null>(null);
  const [playing, setPlaying] = useState<string | null>(null);
  const audio = useRef<HTMLAudioElement | null>(null);
  const picker = useRef<HTMLInputElement | null>(null);
  const replacementPicker = useRef<HTMLInputElement | null>(null);
  const replacementFor = useRef<Prompt | null>(null);

  const pick = (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    if (file) setUploading(file);
    event.target.value = "";
  };

  const pickReplacement = (prompt: Prompt) => {
    replacementFor.current = prompt;
    replacementPicker.current?.click();
  };

  const pickedReplacement = (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    const prompt = replacementFor.current;
    if (file && prompt) setReplacing({ prompt, file });
    event.target.value = "";
  };

  const play = (prompt: Prompt) => {
    audio.current?.pause();
    if (playing === prompt.id) {
      setPlaying(null);
      return;
    }
    const element = new Audio(api.prompts.audioUrl(prompt.id));
    element.addEventListener("ended", () => setPlaying(null));
    element.addEventListener("error", () => {
      setPlaying(null);
      toast("That prompt could not be played in this browser", { error: true });
    });
    audio.current = element;
    setPlaying(prompt.id);
    void element.play().catch(() => setPlaying(null));
  };

  const remove = async (prompt: Prompt) => {
    try {
      await api.prompts.remove(prompt.id);
      await refresh("prompts");
      toast(`“${prompt.name}” deleted`);
    } catch (error) {
      toastError(error);
    }
  };

  const replaceAudio = async (prompt: Prompt, file: File) => {
    // What is playing is the audio about to be replaced.
    if (playing === prompt.id) {
      audio.current?.pause();
      setPlaying(null);
    }
    try {
      const replaced = await api.prompts.replaceAudio(prompt.id, file);
      await refresh("prompts");
      toast(`“${replaced.name}” replaced, now ${duration(replaced.duration_ms)}`);
    } catch (error) {
      toastError(error);
    }
  };

  return (
    <>
      <Topbar
        title="Prompts"
        note={directory.loaded ? `${directory.prompts.length} in the announcement library` : undefined}
        actions={
          <>
            <input ref={picker} type="file" accept="audio/wav,.wav" onChange={pick} className="sr-only" />
            <input
              ref={replacementPicker}
              type="file"
              accept="audio/wav,.wav"
              onChange={pickedReplacement}
              className="sr-only"
            />
            <button className="btn primary" type="button" onClick={() => picker.current?.click()}>
              <Icon name="upload" size={14} strokeWidth={1.8} />
              Upload a WAV
            </button>
          </>
        }
      />
      <div className="page stack">
        <div className="notice info">
          <Icon name="speaker" />
          <span>
            Prompts are WAV files in 8, 16, 24 or 32-bit PCM, floating point, A-law or µ-law, at 8 to 192 kHz. Each is stored
            as 16-bit PCM, and its length, read from the file, is what the simulator uses for timing.
          </span>
        </div>
        <div className="card" style={{ overflow: "hidden" }}>
          {!directory.loaded ? (
            <div className="loading">Loading…</div>
          ) : directory.prompts.length === 0 ? (
            <Empty title="No prompts yet">
              <span>Announcements, menu prompts, hold music and voicemail greetings all come from here.</span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th style={{ width: 44 }} />
                  <th>Prompt</th>
                  <th style={{ width: 110 }}>Length</th>
                  <th style={{ width: 150 }}>Audio</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {directory.prompts.map((prompt) => (
                  <tr key={prompt.id}>
                    <td>
                      <button className="ghost" type="button" title="Play" aria-label={`Play ${prompt.name}`} onClick={() => play(prompt)}>
                        <Icon name={playing === prompt.id ? "stop" : "play"} size={14} />
                      </button>
                    </td>
                    <td style={{ fontWeight: 500 }}>{prompt.name}</td>
                    <td className="mono muted">{duration(prompt.duration_ms)}</td>
                    <td className="mono faint">
                      {prompt.sample_rate / 1000} kHz{" "}
                      {prompt.channels === 1 ? "mono" : prompt.channels === 2 ? "stereo" : `${prompt.channels} channels`}
                    </td>
                    <td className="actions">
                      <button className="link" type="button" onClick={() => setRenaming(prompt)}>
                        Rename
                      </button>
                      <button className="link" style={{ marginLeft: 14 }} type="button" onClick={() => pickReplacement(prompt)}>
                        Replace audio
                      </button>
                      <button className="link danger" style={{ marginLeft: 14 }} type="button" onClick={() => setRemoving(prompt)}>
                        Delete
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </div>
      {uploading ? <UploadPrompt file={uploading} onClose={() => setUploading(null)} /> : null}
      {renaming ? <RenamePrompt prompt={renaming} onClose={() => setRenaming(null)} /> : null}
      {replacing ? (
        <Confirm
          title={`Replace the audio of “${replacing.prompt.name}”?`}
          message={`“${replacing.file.name}” becomes its audio. Every flow, queue and voicemail box that plays “${replacing.prompt.name}” will play the new audio.`}
          confirm="Replace audio"
          onConfirm={() => void replaceAudio(replacing.prompt, replacing.file)}
          onClose={() => setReplacing(null)}
        />
      ) : null}
      {removing ? (
        <Confirm
          title={`Delete “${removing.name}”?`}
          message="A flow, queue or mailbox that plays it keeps it; you will be told which."
          confirm="Delete"
          onConfirm={() => void remove(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </>
  );
}

function UploadPrompt({ file, onClose }: { file: File; onClose: () => void }) {
  const [name, setName] = useState(file.name.replace(/\.wav$/i, ""));
  const [busy, setBusy] = useState(false);
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    try {
      const prompt = await api.prompts.upload(name, file);
      await refresh("prompts");
      toast(`“${prompt.name}” uploaded, ${duration(prompt.duration_ms)}`);
      onClose();
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };
  return (
    <Modal title="Upload a prompt" onClose={onClose}>
      <form className="stack" onSubmit={submit}>
        <Field label="Name" hint={`${file.name} · ${(file.size / 1024).toFixed(0)} kB`}>
          <input className="input" value={name} onChange={(event) => setName(event.target.value)} autoFocus />
        </Field>
        <div className="panel-foot" style={{ marginTop: 4 }}>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy || !name.trim()}>
            {busy ? "Uploading…" : "Upload"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function RenamePrompt({ prompt, onClose }: { prompt: Prompt; onClose: () => void }) {
  const [name, setName] = useState(prompt.name);
  const [busy, setBusy] = useState(false);
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    try {
      await api.prompts.rename(prompt.id, name);
      await refresh("prompts");
      onClose();
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };
  return (
    <Modal title="Rename prompt" onClose={onClose}>
      <form className="stack" onSubmit={submit}>
        <Field label="Name">
          <input className="input" value={name} onChange={(event) => setName(event.target.value)} autoFocus />
        </Field>
        <div className="panel-foot" style={{ marginTop: 4 }}>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy || !name.trim()}>
            Save
          </button>
        </div>
      </form>
    </Modal>
  );
}
