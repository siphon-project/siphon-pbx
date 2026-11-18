// Writing a prompt instead of recording one: type what it should say, pick a voice, and the audio joins
// the announcement library as an ordinary prompt.
//
// Given a `prompt`, it replaces that prompt's audio and the prompt keeps its id and name; given none, it
// adds one. Either way the form says, before anything is sent, where the text is going: the endpoint host
// of the chosen voice's provider. Only the text leaves the machine.

import { type FormEvent, type ReactNode, useEffect, useId, useState } from "react";
import { api } from "../api/client";
import type { AiVoice, Prompt } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { toast } from "../components/Toasts";
import { MAX_PROMPT_TEXT_CHARS, textProblems } from "../aiProviders";
import { refresh, remember } from "../directory";
import { duration } from "../format";
import { holds, missing, useAccess } from "../sections";
import type { Frame } from "./frame";

/** What speaking with this voice sends, and where.
 *
 * Its own component so the claim is in one place and under test: it must name the host the text goes to,
 * say that the text is the only thing that goes, and not overstate what this does. The features this is a
 * foundation for — recognising what a caller said, answering them, transcribing a call — would send a
 * caller's voice off the machine, which is a different thing to agree to and will need its own wording. */
export function WhatLeavesTheMachine({ voice }: { voice: AiVoice }) {
  return (
    <div className="notice info">
      <Icon name="lock" />
      <span>
        Speaking this sends <b>the text above and nothing else</b> to{" "}
        <span className="mono">{voice.endpoint_host}</span>
        {voice.provider_hosting === "local" ? ", which you have marked as your own hardware" : ""}. No call audio and no
        caller information is sent. Once the prompt is written, playing it needs no network at all.
      </span>
    </div>
  );
}

/** Write a new prompt, or rewrite `prompt`'s audio from text. */
export function PromptFromText({
  prompt,
  frame: Frame,
  onClose,
  onWritten,
}: {
  /** The prompt to rewrite; none adds one. */
  prompt?: Prompt;
  frame: Frame;
  onClose: () => void;
  /** Told of the prompt that was written, before the form closes. */
  onWritten?: (prompt: Prompt) => void;
}) {
  const [voices, setVoices] = useState<AiVoice[] | null>(null);
  const [voiceId, setVoiceId] = useState("");
  const [name, setName] = useState(prompt?.name ?? "");
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Speak sits in the frame's footer, outside the form, and submits it by its id.
  const form = useId();

  useEffect(() => {
    let live = true;
    api.ai
      .voices()
      .then((found) => {
        if (!live) return;
        setVoices(found);
        setVoiceId((chosen) => chosen || (found[0]?.id ?? ""));
      })
      .catch((failure: unknown) => {
        if (!live) return;
        setVoices([]);
        setError(failure instanceof Error ? failure.message : String(failure));
      });
    return () => {
      live = false;
    };
  }, []);

  const voice = voices?.find((candidate) => candidate.id === voiceId) ?? null;
  const problems = voices === null ? [] : textProblems(text, voiceId, name);
  const remaining = MAX_PROMPT_TEXT_CHARS - text.trim().length;

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (problems.length > 0) return;
    setError(null);
    setBusy(true);
    try {
      const written = prompt
        ? await api.prompts.replaceAudioFromText(prompt.id, voiceId, text)
        : await api.prompts.fromText(name, voiceId, text);
      remember("prompts", written);
      await refresh("prompts");
      toast(`“${written.name}” written, ${duration(written.duration_ms)}`);
      onWritten?.(written);
      onClose();
    } catch (failure) {
      // The form stays open with the provider's own reason in it, so the text can be fixed right here.
      setError(failure instanceof Error ? failure.message : String(failure));
      setBusy(false);
    }
  };

  return (
    <Frame
      title={prompt ? `Rewrite “${prompt.name}”` : "Write a prompt"}
      onClose={onClose}
      footer={
        <>
          <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
            {problems[0] ?? ""}
          </span>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button
            className="btn primary"
            type="submit"
            form={form}
            disabled={busy || voices === null || problems.length > 0}
          >
            {busy ? "Speaking…" : prompt ? "Speak and replace" : "Speak"}
          </button>
        </>
      }
    >
      <form id={form} className="stack" onSubmit={submit}>
        {voices !== null && voices.length === 0 ? (
          <div className="notice warn">
            <Icon name="warning" />
            <span>
              No voices are set up yet. Add a provider and a voice under AI providers, then come back here.
            </span>
          </div>
        ) : null}
        {prompt ? null : (
          <Field label="Name">
            <input
              className="input"
              value={name}
              onChange={(event) => setName(event.target.value)}
              disabled={busy}
              autoFocus
            />
          </Field>
        )}
        <Field
          label="Voice"
          hint={
            voice
              ? `${voice.provider_name} · ${voice.model}${voice.voice ? ` · ${voice.voice}` : ""}`
              : "One of the voices set up under AI providers."
          }
        >
          <select
            className="select"
            value={voiceId}
            onChange={(event) => setVoiceId(event.target.value)}
            disabled={busy || voices === null || voices.length === 0}
          >
            {voices === null ? <option value="">Loading…</option> : null}
            {voices?.map((candidate) => (
              <option key={candidate.id} value={candidate.id}>
                {candidate.name}
              </option>
            ))}
          </select>
        </Field>
        <Field
          label="What it says"
          hint={`${remaining < 0 ? 0 : remaining} characters left of ${MAX_PROMPT_TEXT_CHARS}. Write it as it should be heard: punctuation is what gives the pauses.`}
        >
          <textarea
            className="textarea"
            rows={5}
            value={text}
            onChange={(event) => setText(event.target.value)}
            disabled={busy}
            autoFocus={Boolean(prompt)}
          />
        </Field>
        {/* Said here, at the moment the text is about to go, and naming the host it goes to. */}
        {voice ? <WhatLeavesTheMachine voice={voice} /> : null}
        {prompt ? (
          <span className="hint">
            The prompt keeps its name, so every flow, queue and voicemail box that plays it plays the new audio.
          </span>
        ) : null}
        {error ? (
          <div className="notice crit">
            <Icon name="warning" />
            <span>{error}</span>
          </div>
        ) : null}
      </form>
    </Frame>
  );
}

/** Rewriting a prompt's audio from text, as a field beside "Replace audio" in the prompt editor. */
export function PromptFromTextField({ prompt, dialog }: { prompt: Prompt; dialog: Frame }): ReactNode {
  const [writing, setWriting] = useState(false);
  // Speaking text goes through an AI voice, which is the data sharing section's, not the prompts section's.
  if (!holds(useAccess(), "data_sharing")) {
    return (
      <div className="field">
        <span className="label">Written audio</span>
        <span className="hint">Rewriting from text needs the data sharing section: {missing("data_sharing")}</span>
      </div>
    );
  }
  return (
    <div className="field">
      <span className="label">Written audio</span>
      <div className="row">
        <span className="faint" style={{ fontSize: 12.5 }}>
          Replace this prompt's audio by writing what it should say.
        </span>
        <button
          className="btn small"
          type="button"
          style={{ marginLeft: "auto", flex: "none" }}
          onClick={() => setWriting(true)}
        >
          <Icon name="braces" size={13} strokeWidth={1.8} />
          Rewrite from text
        </button>
      </div>
      {writing ? <PromptFromText prompt={prompt} frame={dialog} onClose={() => setWriting(false)} /> : null}
    </div>
  );
}
