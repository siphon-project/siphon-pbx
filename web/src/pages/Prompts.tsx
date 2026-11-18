import { type ChangeEvent, useRef, useState } from "react";
import { api } from "../api/client";
import type { Prompt } from "../api/types";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { refresh, useDirectory } from "../directory";
import { duration } from "../format";
import { PromptEditor } from "../resources/PromptEditor";
import { PromptFromText } from "../resources/PromptFromText";
import { holds, useAccess } from "../sections";
import { AUDIO_FILES, PromptUpload, ReplaceAudio, replacePromptAudio } from "../resources/PromptUpload";

export function Prompts() {
  // Writing a prompt from text speaks it through an AI voice, which is the data sharing section's.
  const maySpeak = holds(useAccess(), "data_sharing");
  const directory = useDirectory();
  const [uploading, setUploading] = useState<File | null>(null);
  /** Writing a prompt from text: a prompt to rewrite, or null for a new one. */
  const [writing, setWriting] = useState<{ prompt: Prompt | null } | null>(null);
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

  const replaceAudio = (prompt: Prompt, file: File) => {
    // What is playing is the audio about to be replaced.
    if (playing === prompt.id) {
      audio.current?.pause();
      setPlaying(null);
    }
    void replacePromptAudio(prompt, file);
  };

  return (
    <>
      <Topbar
        title="Prompts"
        note={directory.loaded ? `${directory.prompts.length} in the announcement library` : undefined}
        actions={
          <>
            <input ref={picker} type="file" accept={AUDIO_FILES} onChange={pick} className="sr-only" />
            <input
              ref={replacementPicker}
              type="file"
              accept={AUDIO_FILES}
              onChange={pickedReplacement}
              className="sr-only"
            />
            {maySpeak ? (
              <button className="btn" type="button" onClick={() => setWriting({ prompt: null })}>
                <Icon name="braces" size={14} strokeWidth={1.8} />
                Write a prompt
              </button>
            ) : null}
            <button className="btn primary" type="button" onClick={() => picker.current?.click()}>
              <Icon name="upload" size={14} strokeWidth={1.8} />
              Upload audio
            </button>
          </>
        }
      />
      <div className="page stack">
        <div className="notice info">
          <Icon name="speaker" />
          <span>
            WAV files in 8, 16, 24 or 32-bit PCM, floating point, A-law or µ-law, at 8 to 192 kHz, are converted on the
            server. Other audio this browser can play (MP3 and so on) is converted to 16 kHz mono WAV before it is sent.
            Every prompt is stored as 16-bit PCM, and its length, read from the file, is what the simulator uses for timing.
          </span>
        </div>
        <div className="card table-card">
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
                      {maySpeak ? (
                        <button
                          className="link"
                          style={{ marginLeft: 14 }}
                          type="button"
                          onClick={() => setWriting({ prompt })}
                        >
                          Rewrite from text
                        </button>
                      ) : null}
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
      {uploading ? <PromptUpload file={uploading} frame={Modal} onClose={() => setUploading(null)} /> : null}
      {writing ? (
        <PromptFromText
          {...(writing.prompt ? { prompt: writing.prompt } : {})}
          frame={Modal}
          onClose={() => {
            // What is playing is the audio that may just have been replaced.
            if (writing.prompt && playing === writing.prompt.id) {
              audio.current?.pause();
              setPlaying(null);
            }
            setWriting(null);
          }}
        />
      ) : null}
      {renaming ? <PromptEditor prompt={renaming} title="Rename prompt" frame={Modal} onClose={() => setRenaming(null)} /> : null}
      {replacing ? (
        <ReplaceAudio
          prompt={replacing.prompt}
          file={replacing.file}
          onConfirm={() => replaceAudio(replacing.prompt, replacing.file)}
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
