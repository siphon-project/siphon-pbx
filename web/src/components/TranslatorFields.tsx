// The fields an organisation's translator and the operator's have in common: where it is, the secret it
// proves itself with, and the sample rate it takes. One component, so the two pages cannot come to ask for
// different things.
//
// **Nothing translates a call yet**, and the pages that use this say so: these are the settings a later flow
// step reads.

import { Field } from "./Fields";
import type { TranslatorForm } from "../translators";

export function TranslatorFields<Form extends TranslatorForm>({
  form,
  onChange,
  rates,
  hasStoredSecret,
  secretHint,
}: {
  form: Form;
  onChange: (form: Form) => void;
  /** The rates the server accepts, as it served them. */
  rates: readonly number[];
  hasStoredSecret: boolean;
  /** What the secret is for, said beside the field. */
  secretHint: string;
}) {
  return (
    <>
      <Field
        label="Address"
        hint="The WebSocket address the media engine will dial with both parties of a call. wss:// anywhere, or ws:// only to a loopback address written out."
      >
        <input
          className="input mono"
          type="text"
          value={form.endpoint}
          placeholder="wss://translate.example.com/calls"
          onChange={(event) => onChange({ ...form, endpoint: event.target.value })}
        />
      </Field>
      <Field
        label="Secret"
        hint={
          hasStoredSecret
            ? "Stored. Leave blank to keep it; type a new one to replace it. It cannot be read back."
            : secretHint
        }
      >
        <input
          className="input mono"
          type="password"
          value={form.secret}
          autoComplete="new-password"
          placeholder={hasStoredSecret ? "Unchanged" : ""}
          onChange={(event) => onChange({ ...form, secret: event.target.value })}
        />
      </Field>
      <Field label="Sample rate" hint="The rate of the audio the translator takes, in hertz. Pick the one it was built for.">
        <select
          className="select"
          value={form.sampleRate}
          onChange={(event) => onChange({ ...form, sampleRate: Number(event.target.value) })}
        >
          {rates.map((rate) => (
            <option key={rate} value={rate}>
              {rate / 1000} kHz
            </option>
          ))}
        </select>
      </Field>
    </>
  );
}
