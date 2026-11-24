// Small form pieces used on every page.

import type { ReactNode } from "react";

export function Field({ label, hint, children }: { label: ReactNode; hint?: ReactNode; children: ReactNode }) {
  return (
    <label className="field">
      <span className="label">{label}</span>
      {children}
      {hint ? <span className="hint">{hint}</span> : null}
    </label>
  );
}

export function Switch({
  on,
  onChange,
  label,
  disabled,
}: {
  on: boolean;
  onChange: (on: boolean) => void;
  label: string;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={on}
      aria-label={label}
      disabled={disabled}
      className={on ? "switch on" : "switch"}
      onClick={() => onChange(!on)}
    />
  );
}

export function SwitchRow({
  label,
  hint,
  on,
  onChange,
  disabled,
}: {
  label: string;
  hint?: string;
  on: boolean;
  onChange: (on: boolean) => void;
  disabled?: boolean;
}) {
  return (
    <div className="stack-tight" style={{ gap: 2 }}>
      <div className="switch-row">
        <span>{label}</span>
        <Switch on={on} onChange={onChange} label={label} disabled={disabled} />
      </div>
      {hint ? <span className="hint">{hint}</span> : null}
    </div>
  );
}

/** A number input that reports whole numbers, or null while empty. */
export function NumberInput({
  value,
  onChange,
  min,
  max,
  mono = true,
  suffix,
}: {
  value: number | null;
  onChange: (value: number | null) => void;
  min?: number;
  max?: number;
  mono?: boolean;
  suffix?: string;
}) {
  const input = (
    <input
      className={mono ? "input mono" : "input"}
      type="number"
      inputMode="numeric"
      value={value ?? ""}
      min={min}
      max={max}
      onChange={(event) => {
        const text = event.target.value;
        onChange(text === "" ? null : Math.trunc(Number(text)));
      }}
    />
  );
  if (!suffix) return input;
  return (
    <span className="row" style={{ gap: 6 }}>
      {input}
      <span className="faint" style={{ fontSize: 12 }}>
        {suffix}
      </span>
    </span>
  );
}
