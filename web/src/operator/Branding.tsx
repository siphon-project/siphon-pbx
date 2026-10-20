// The deployment's brand: the name it goes by, its colours, corners and links, its images and fonts, and what
// it calls itself on the wire.
// One brand for the whole deployment, so it is the operator's to set, and every organisation's pages carry
// it. The server is the judge of every value (a colour white text is unreadable on, a SIP product a scanner
// would match); a refusal comes back with its reason and is shown as it is.

import { type CSSProperties, type ChangeEvent, useCallback, useEffect, useRef, useState } from "react";
import { api } from "../api/client";
import type {
  BrandAsset,
  BrandAssetKind,
  BrandDefaultTheme,
  BrandRadius,
  BrandSettings,
  Branding,
  StatusBrand,
} from "../api/types";
import { brandAssetUrl, brandFrom, brandTokens, isHexColour, setBrand, settingsOf } from "../brand";
import { Brand } from "../components/Brand";
import { Field, SwitchRow } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";

/** What the fonts ask of an operator. */
export const FONT_NOTE =
  "WOFF2, at most 1 MiB. A variable font is recommended: the app uses weights from 400 to 700. You are responsible for the font's licence.";

/** Each file the brand may hold, as the Images and fonts panel offers it. The server reads each type from
 *  the bytes; `accept` only narrows the picker. */
export const ASSET_FIELDS: { kind: BrandAssetKind; label: string; hint: string; accept: string; image: boolean }[] = [
  {
    kind: "mark",
    label: "Mark",
    hint: "The square logo tile, and the favicon while none is set below. PNG, WebP or SVG, at most 256 KiB.",
    accept: "image/png,image/webp,image/svg+xml",
    image: true,
  },
  {
    kind: "logo_light",
    label: "Full logo",
    hint: "Shown instead of the tile and the name. PNG, WebP or SVG, at most 256 KiB, about 34 px high.",
    accept: "image/png,image/webp,image/svg+xml",
    image: true,
  },
  {
    kind: "logo_dark",
    label: "Full logo, dark theme",
    hint: "Optional. Without it the full logo shows in both themes.",
    accept: "image/png,image/webp,image/svg+xml",
    image: true,
  },
  {
    kind: "favicon",
    label: "Favicon",
    hint: "The browser tab's icon, before the mark. ICO, PNG or SVG, at most 256 KiB. A PNG is also the home screen icon.",
    accept: "image/x-icon,image/vnd.microsoft.icon,image/png,image/svg+xml,.ico",
    image: true,
  },
  {
    kind: "favicon_dark",
    label: "Favicon, dark system",
    hint: "Optional, for a browser whose system prefers dark.",
    accept: "image/x-icon,image/vnd.microsoft.icon,image/png,image/svg+xml,.ico",
    image: true,
  },
  {
    kind: "font_body",
    label: "Body font",
    hint: `The text of every page. ${FONT_NOTE}`,
    accept: "font/woff2,.woff2",
    image: false,
  },
  {
    kind: "font_display",
    label: "Display font",
    hint: "Headings and the name. Without it they use the body font.",
    accept: "font/woff2,.woff2",
    image: false,
  },
];

/** The corner presets, in the order the picker shows them. */
export const RADIUS_CHOICES: { value: BrandRadius; label: string }[] = [
  { value: "sharp", label: "Sharp" },
  { value: "default", label: "Default" },
  { value: "round", label: "Round" },
];

/** The default themes, in the order the picker shows them, as the reader's own menu orders them. */
export const DEFAULT_THEME_CHOICES: { value: BrandDefaultTheme; label: string }[] = [
  { value: "system", label: "System" },
  { value: "light", label: "Light" },
  { value: "dark", label: "Dark" },
];

/** What the default theme does, and whom it leaves alone. */
export const DEFAULT_THEME_NOTE =
  "What pages open in for someone who has not chosen a theme. Anyone who picks one in their own menu keeps it.";

/** What telephony is told, and when it hears it: siphon-sip reads its identity from the configuration a
 *  deploy renders, and takes a new one on a reload, so registrations and calls are not dropped for it. */
export const SIP_PRODUCT_NOTE = "Phones and carriers see this from the next deploy, with no telephony restart.";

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
    assets: stored.assets.map((asset) => asset.kind),
    radius: draft.radius,
    support_url: draft.support_url?.trim() || null,
    docs_url: draft.docs_url?.trim() || null,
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

  const upload = (kind: BrandAssetKind, label: string, file: Blob) =>
    void write(() => api.operator.branding.setAsset(kind, file), `${label} saved`, true);
  const remove = (kind: BrandAssetKind, label: string) =>
    void write(() => api.operator.branding.clearAsset(kind), `${label} removed`, true);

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
          <div className="field">
            <span className="label">Corners</span>
            <div className="seg" role="radiogroup" aria-label="Corners">
              {RADIUS_CHOICES.map((choice) => (
                <button
                  key={choice.value}
                  type="button"
                  role="radio"
                  aria-checked={draft.radius === choice.value}
                  className={draft.radius === choice.value ? "on" : undefined}
                  onClick={() => set({ radius: choice.value })}
                >
                  {choice.label}
                </button>
              ))}
            </div>
            <span className="hint">How round buttons, fields, cards and dialogs are. Circles stay circles.</span>
          </div>
          <div className="field">
            <span className="label">Default theme</span>
            <div className="seg" role="radiogroup" aria-label="Default theme">
              {DEFAULT_THEME_CHOICES.map((choice) => (
                <button
                  key={choice.value}
                  type="button"
                  role="radio"
                  aria-checked={draft.default_theme === choice.value}
                  className={draft.default_theme === choice.value ? "on" : undefined}
                  onClick={() => set({ default_theme: choice.value })}
                >
                  {choice.label}
                </button>
              ))}
            </div>
            <span className="hint">{DEFAULT_THEME_NOTE}</span>
          </div>
          <Field label="Support link" hint="Optional. Shown to an organisation's people beside their account. https:// or mailto:.">
            <input
              className="input"
              value={draft.support_url ?? ""}
              maxLength={512}
              spellCheck={false}
              placeholder="https://help.example.com"
              onChange={(event) => set({ support_url: event.target.value })}
            />
          </Field>
          <Field label="Documentation link" hint="Optional. Shown beside the support link. https:// only.">
            <input
              className="input"
              value={draft.docs_url ?? ""}
              maxLength={512}
              spellCheck={false}
              placeholder="https://docs.example.com"
              onChange={(event) => set({ docs_url: event.target.value })}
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
              title="Fills in the stock values. Nothing changes until you save; each image and font has its own Remove."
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
            <h2>Images and fonts</h2>
          </div>
          {ASSET_FIELDS.map((field) => (
            <AssetField
              key={field.kind}
              field={field}
              stored={stored.assets.find((asset) => asset.kind === field.kind)}
              revision={stored.revision}
              busy={busy}
              onUpload={(file) => upload(field.kind, field.label, file)}
              onRemove={() => remove(field.kind, field.label)}
            />
          ))}
          <span className="hint">Each file is saved as soon as it is chosen.</span>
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
          <p className="muted">The quick brown fox answers the call.</p>
          <input className="input" readOnly tabIndex={-1} value="office@example.com" />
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

/** One of the brand's files: what is stored (an image shown as it is, a font named by its size), and the
 *  buttons to replace or remove it. */
function AssetField({
  field,
  stored,
  revision,
  busy,
  onUpload,
  onRemove,
}: {
  field: (typeof ASSET_FIELDS)[number];
  stored: BrandAsset | undefined;
  revision: number;
  busy: boolean;
  onUpload: (file: Blob) => void;
  onRemove: () => void;
}) {
  const picker = useRef<HTMLInputElement>(null);
  const pick = (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = "";
    if (file) onUpload(file);
  };
  return (
    <div className="field">
      <span className="label">{field.label}</span>
      <div className="row">
        {stored && field.image ? <img className="asset-preview" src={brandAssetUrl(field.kind, revision)} alt="" /> : null}
        {stored ? (
          <span className="mono faint" style={{ fontSize: 12 }}>
            {stored.content_type}, {(stored.bytes / 1024).toFixed(1)} KiB
          </span>
        ) : (
          <span className="faint">{field.kind === "mark" ? "The stock mark" : "None"}</span>
        )}
        <input ref={picker} type="file" accept={field.accept} onChange={pick} className="sr-only" aria-label={`${field.label} file`} />
        <span className="row" style={{ marginLeft: "auto", gap: 8 }}>
          {stored ? (
            <button className="btn small" type="button" disabled={busy} onClick={onRemove}>
              Remove
            </button>
          ) : null}
          <button className="btn small" type="button" disabled={busy} onClick={() => picker.current?.click()}>
            <Icon name="upload" size={14} />
            {stored ? "Replace" : "Upload"}
          </button>
        </span>
      </div>
      <span className="hint">{field.hint}</span>
    </div>
  );
}
