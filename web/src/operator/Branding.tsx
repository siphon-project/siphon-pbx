// The deployment's brand: the name it goes by, its colours, its mark, and what it calls itself on the wire.
// One brand for the whole deployment, so it is the operator's to set, and every organisation's pages carry
// it. The server is the judge of every value (a colour white text is unreadable on, a SIP product a scanner
// would match); a refusal comes back with its reason and is shown as it is.

import { type CSSProperties, type ChangeEvent, useCallback, useEffect, useRef, useState } from "react";
import { api } from "../api/client";
import type { BrandSettings, Branding, StatusBrand } from "../api/types";
import { brandFrom, brandTokens, isHexColour, setBrand, settingsOf } from "../brand";
import { Brand } from "../components/Brand";
import { Field, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";

/** The image types the server takes for a mark. It reads the type from the bytes; this only narrows the picker. */
const MARK_TYPES = "image/png,image/webp,image/svg+xml";

/** What telephony is told, and when it hears it: siphon-sip reads its identity only when it starts. */
export const SIP_PRODUCT_NOTE = "Phones and carriers see this from the next telephony restart (any deploy).";

export function BrandingPage({ release }: { release: string }) {
  const [stored, setStored] = useState<Branding | undefined>(undefined);

  const load = useCallback(async () => {
    try {
      setStored(await api.operator.branding.get());
    } catch (error) {
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  // Whatever the server answered a write with is the brand from now on: the console's own wordmark and
  // colours change with it, without a reload.
  const remember = useCallback((branding: Branding) => {
    setStored(branding);
    setBrand(brandFrom(branding));
  }, []);

  return (
    <>
      <Topbar title="Branding" />
      <div className="page">
        {stored === undefined ? <div className="loading">Loading…</div> : <BrandingForm stored={stored} release={release} onStored={remember} />}
      </div>
    </>
  );
}

/** The dark accent a preview shows: none while the field is empty (the theme derives one), the typed colour
 *  once it is one, and the saved one while it is half typed. */
function darkAccentOf(draft: string | null, saved: string | null): string | null {
  if (!draft?.trim()) return null;
  return isHexColour(draft) ? draft : saved;
}

/** The values a preview shows: the draft where it is usable, the saved brand where it is not yet. */
export function previewOf(draft: BrandSettings, stored: Branding): StatusBrand {
  const colour = (value: string, saved: string) => (isHexColour(value) ? value : saved);
  return {
    product_name: draft.product_name.trim() || stored.product_name,
    accent: colour(draft.accent, stored.accent),
    accent_dark: darkAccentOf(draft.accent_dark, stored.accent_dark),
    gradient_start: colour(draft.gradient_start, stored.gradient_start),
    gradient_end: colour(draft.gradient_end, stored.gradient_end),
    has_mark: stored.mark !== null,
    revision: stored.revision,
    show_release: draft.show_release,
  };
}

function sameSettings(a: BrandSettings, b: BrandSettings): boolean {
  return JSON.stringify(settingsOf(a)) === JSON.stringify(settingsOf(b));
}

export function BrandingForm({
  stored,
  release,
  onStored,
}: {
  stored: Branding;
  release: string;
  onStored: (branding: Branding) => void;
}) {
  const [draft, setDraft] = useState<BrandSettings>(() => settingsOf(stored));
  const [busy, setBusy] = useState(false);
  const [previewTheme, setPreviewTheme] = useState<"light" | "dark">("light");
  const picker = useRef<HTMLInputElement>(null);

  const changed = !sameSettings(draft, stored);
  const atDefaults = sameSettings(draft, stored.defaults);
  const preview = previewOf(draft, stored);
  const set = (change: Partial<BrandSettings>) => setDraft((current) => ({ ...current, ...change }));

  const write = async (call: () => Promise<Branding>, done: string, keepDraft: boolean) => {
    setBusy(true);
    try {
      const answered = await call();
      onStored(answered);
      // A mark is written on its own, so whatever is being edited beside it is kept.
      if (!keepDraft) setDraft(settingsOf(answered));
      toast(done);
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  const pick = (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = "";
    if (file) void write(() => api.operator.branding.setMark(file), "Mark saved", true);
  };

  return (
    <div className="split">
      <div className="stack">
        <div className="card panel stack">
          <div className="panel-head">
            <h2>Name and colours</h2>
          </div>
          <Field label="Product name" hint="The wordmark, the browser tab and the sign-in pages. 1 to 40 characters.">
            <input className="input" value={draft.product_name} maxLength={40} onChange={(event) => set({ product_name: event.target.value })} />
          </Field>
          <ColourField
            label="Accent"
            hint="Primary buttons, links and selection. White text has to be readable on it."
            value={draft.accent}
            onChange={(accent) => set({ accent })}
          />
          <ColourField
            label="Accent in the dark theme"
            hint="Optional. Dark text has to be readable on it, and it has to read on the dark surfaces as a link. Left empty, it is the accent lightened."
            value={draft.accent_dark ?? ""}
            optional
            onChange={(accent_dark) => set({ accent_dark })}
          />
          <ColourField
            label="Gradient start"
            hint="The logo tile and the wordmark's last word run from this colour…"
            value={draft.gradient_start}
            onChange={(gradient_start) => set({ gradient_start })}
          />
          <ColourField label="Gradient end" hint="…to this one." value={draft.gradient_end} onChange={(gradient_end) => set({ gradient_end })} />
          <Field label="SIP product" hint={SIP_PRODUCT_NOTE}>
            <input
              className="input mono"
              value={draft.sip_product}
              spellCheck={false}
              onChange={(event) => set({ sip_product: event.target.value })}
            />
          </Field>
          <SwitchRow
            label="Show the release to organisations"
            hint="Whether an organisation's sidebar and settings show the version. The operator console always does."
            on={draft.show_release}
            onChange={(show_release) => set({ show_release })}
          />
          <div className="panel-foot">
            <button
              className="btn"
              type="button"
              disabled={busy || atDefaults}
              title="Fills in the stock values. Nothing changes until you save; the mark has its own Remove."
              onClick={() => setDraft(settingsOf(stored.defaults))}
            >
              Reset to default
            </button>
            <button
              className="btn primary"
              type="button"
              disabled={busy || !changed}
              onClick={() => void write(() => api.operator.branding.set(draft), "Branding saved", false)}
            >
              {busy ? "Saving…" : changed ? "Save changes" : "Saved"}
            </button>
          </div>
        </div>

        <div className="card panel stack">
          <div className="panel-head">
            <h2>Mark</h2>
          </div>
          <div className="field">
            <span className="label">Logo tile and favicon</span>
            <div className="row">
              {stored.mark ? (
                <span className="mono faint" style={{ fontSize: 12 }}>
                  {stored.mark.content_type}, {(stored.mark.bytes / 1024).toFixed(1)} KiB
                </span>
              ) : (
                <span className="faint">The stock mark</span>
              )}
              <input ref={picker} type="file" accept={MARK_TYPES} onChange={pick} className="sr-only" />
              <span className="row" style={{ marginLeft: "auto", gap: 8 }}>
                {stored.mark ? (
                  <button
                    className="btn small"
                    type="button"
                    disabled={busy}
                    onClick={() => void write(() => api.operator.branding.clearMark(), "Back to the stock mark", true)}
                  >
                    Remove
                  </button>
                ) : null}
                <button className="btn small" type="button" disabled={busy} onClick={() => picker.current?.click()}>
                  <Icon name="upload" size={14} />
                  {stored.mark ? "Replace" : "Upload"}
                </button>
              </span>
            </div>
            <span className="hint">PNG, WebP or SVG, at most 256 KiB, shown square. It is saved as soon as it is chosen.</span>
          </div>
        </div>
      </div>

      <div className="card panel stack brand-preview" data-theme={previewTheme} style={brandTokens(preview) as CSSProperties}>
        <div className="panel-head">
          <h2>Preview</h2>
          <span className="faint" style={{ fontSize: 12 }}>
            {changed ? "unsaved" : "as saved"}
          </span>
          <div className="seg brand-preview-theme" role="radiogroup" aria-label="Preview theme">
            {(["light", "dark"] as const).map((theme) => (
              <button
                key={theme}
                type="button"
                role="radio"
                aria-checked={previewTheme === theme}
                className={previewTheme === theme ? "on" : undefined}
                onClick={() => setPreviewTheme(theme)}
              >
                <Icon name={theme === "light" ? "sun" : "moon"} size={14} />
                {theme === "light" ? "Light" : "Dark"}
              </button>
            ))}
          </div>
        </div>
        <div className="brand-preview-sidebar" aria-hidden="true">
          <Brand layout="sidebar" brand={preview} tag="Example organisation" />
          <div className="nav">
            <span className="nav-item on">
              <Icon name="flows" size={17} strokeWidth={1.5} />
              Flows
            </span>
            <span className="nav-item">
              <Icon name="calendar" size={17} strokeWidth={1.5} />
              Schedules
            </span>
          </div>
          {preview.show_release ? (
            <div className="sidebar-foot">
              <span>
                {preview.product_name} {release}
              </span>
            </div>
          ) : null}
        </div>
        <div className="brand-preview-card" aria-hidden="true">
          <Brand brand={preview} />
          <h1 style={{ fontSize: 18 }}>Sign in</h1>
          <button className="btn primary" type="button" tabIndex={-1}>
            Sign in
          </button>
        </div>
      </div>
    </div>
  );
}

/** A colour as the server takes it, `#rrggbb`: a picker, and the same value as text for pasting one. An
 *  optional one may be left empty, and offers to empty it again. */
function ColourField({
  label,
  hint,
  value,
  optional = false,
  onChange,
}: {
  label: string;
  hint: string;
  value: string;
  optional?: boolean;
  onChange: (value: string) => void;
}) {
  return (
    <div className="field">
      <span className="label">{label}</span>
      <div className="colour-field">
        <input
          type="color"
          aria-label={`${label}, picker`}
          value={isHexColour(value) ? value.toLowerCase() : "#000000"}
          onChange={(event) => onChange(event.target.value)}
        />
        <input
          className="input mono"
          aria-label={label}
          value={value}
          maxLength={7}
          spellCheck={false}
          placeholder={optional ? "Derived" : undefined}
          onChange={(event) => onChange(event.target.value.trim())}
        />
        {optional && value ? (
          <button className="btn small" type="button" onClick={() => onChange("")}>
            Clear
          </button>
        ) : null}
      </div>
      <span className="hint">{hint}</span>
    </div>
  );
}
