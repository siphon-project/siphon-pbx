// The Advanced tab of both voice-bot forms: the media engine's audio settings, one row each, on top of the
// bot's `media` preset.
//
// Each row shows what the preset runs the setting at, greyed, and a field to change it. A row left alone stays
// the preset's and is sent as nothing; "Reset to preset" gives one row back, and the button above the groups
// gives every row back. A row that does nothing with the others as they stand (the echo settings with the
// canceller off, the detector's settings with detection off, the energy detector's two under the neural one)
// is disabled, and says what would open it.
//
// Every word about a setting is the server's (`/voice-bot-audio`): this component names the groups and lays the
// rows out, and offers nothing the server did not describe.

import type { AudioSettingDescription, AudioValue, VoiceBotAudio, VoiceBotMedia } from "../api/types";
import {
  AUDIO_GROUPS,
  applies,
  audioProblems,
  changedCount,
  effectiveAudio,
  overriding,
  presetValue,
  resetting,
  settingsIn,
  shown,
  whyNotApplicable,
} from "../voiceBotAudio";

export function AudioSettings({
  catalogue,
  media,
  value,
  onChange,
  readOnly,
}: {
  catalogue: AudioSettingDescription[] | null;
  media: VoiceBotMedia;
  value: VoiceBotAudio;
  onChange: (value: VoiceBotAudio) => void;
  /** Why nothing here can be changed, which disables every row; undefined when it can. */
  readOnly?: string;
}) {
  if (catalogue === null) return <div className="loading">Loading…</div>;
  const running = effectiveAudio(catalogue, media, value);
  const changed = changedCount(value);
  const problems = audioProblems(catalogue, value);
  return (
    <div className="stack audio-settings">
      {readOnly ? (
        <div className="notice warn">
          <span>{readOnly}</span>
        </div>
      ) : null}
      <div className="audio-settings-head">
        <span className="hint">
          Each setting is the preset&rsquo;s unless it is changed here. A change goes to the media engine with
          each call the bot takes, and nothing restarts.
        </span>
        <button
          className="btn"
          type="button"
          disabled={readOnly !== undefined || changed === 0}
          onClick={() => onChange({})}
        >
          Reset all to preset
        </button>
      </div>
      {AUDIO_GROUPS.map(({ group, label }) => {
        const rows = settingsIn(catalogue, group);
        if (rows.length === 0) return null;
        return (
          <section key={group} className="audio-group">
            <h3 className="audio-group-title">{label}</h3>
            {rows.map((description) => (
              <AudioRow
                key={description.setting}
                description={description}
                preset={presetValue(description, media)}
                own={value[description.setting]}
                applicable={applies(description, running)}
                readOnly={readOnly !== undefined}
                onSet={(next) => onChange(overriding(value, description.setting, next))}
                onReset={() => onChange(resetting(value, description.setting))}
              />
            ))}
          </section>
        );
      })}
      {problems.length > 0 ? (
        <div className="notice crit">
          <span>{problems[0]}</span>
        </div>
      ) : null}
    </div>
  );
}

function AudioRow({
  description,
  preset,
  own,
  applicable,
  readOnly,
  onSet,
  onReset,
}: {
  description: AudioSettingDescription;
  preset: AudioValue | null;
  own: AudioValue | undefined;
  applicable: boolean;
  readOnly: boolean;
  onSet: (value: AudioValue) => void;
  onReset: () => void;
}) {
  const overridden = own !== undefined;
  const disabled = readOnly || !applicable;
  const presetText = shown(description, preset);
  const why = applicable ? null : whyNotApplicable(description);
  return (
    <div className={applicable ? "audio-row" : "audio-row inapplicable"} data-setting={description.setting}>
      <div className="audio-row-label">
        <span className="mono">{description.setting}</span>
        {overridden ? <span className="pill">changed</span> : null}
        <span className="hint">{description.describes}</span>
        {why ? <span className="hint">{why}</span> : null}
      </div>
      <span className="audio-row-preset faint">Preset: {presetText}</span>
      <div className="audio-row-control">
        <AudioControl
          description={description}
          presetText={presetText}
          own={own}
          disabled={disabled}
          onSet={onSet}
          onReset={onReset}
        />
        {overridden ? (
          <button className="link" type="button" disabled={readOnly} onClick={onReset}>
            Reset to preset
          </button>
        ) : null}
      </div>
    </div>
  );
}

/** The field a row is changed with: empty, or the preset's option, means the preset's value. */
function AudioControl({
  description,
  presetText,
  own,
  disabled,
  onSet,
  onReset,
}: {
  description: AudioSettingDescription;
  presetText: string;
  own: AudioValue | undefined;
  disabled: boolean;
  onSet: (value: AudioValue) => void;
  onReset: () => void;
}) {
  const label = `${description.setting}, ${description.allowed}`;
  if (description.kind === "number") {
    return (
      <input
        className="input mono"
        type="number"
        aria-label={label}
        placeholder={presetText}
        min={description.minimum}
        max={description.maximum}
        step={description.step ?? 1}
        value={typeof own === "number" ? own : ""}
        disabled={disabled}
        onChange={(event) => {
          const typed = event.target.value.trim();
          if (typed === "") onReset();
          else onSet(Number(typed));
        }}
      />
    );
  }
  const options: { value: string; label: string }[] =
    description.kind === "switch"
      ? [
          { value: "true", label: "On" },
          { value: "false", label: "Off" },
        ]
      : (description.choices ?? []).map((choice) => ({ value: choice, label: choice }));
  return (
    <select
      className="select"
      aria-label={label}
      value={own === undefined ? "" : String(own)}
      disabled={disabled}
      onChange={(event) => {
        const chosen = event.target.value;
        if (chosen === "") onReset();
        else if (description.kind === "switch") onSet(chosen === "true");
        else onSet(chosen);
      }}
    >
      <option value="">The preset&rsquo;s ({presetText})</option>
      {options.map((option) => (
        <option key={option.value} value={option.value}>
          {option.label}
        </option>
      ))}
    </select>
  );
}

/** The two tabs of a voice-bot form. */
export type VoiceBotTab = "general" | "advanced";

/** The tab bar both voice-bot forms show above their fields. */
export function VoiceBotTabs({
  tab,
  onTab,
  changed,
}: {
  tab: VoiceBotTab;
  onTab: (tab: VoiceBotTab) => void;
  /** How many audio settings the bot changes, shown on the Advanced tab. */
  changed: number;
}) {
  return (
    <div className="form-tabs" role="tablist">
      <button
        type="button"
        role="tab"
        aria-selected={tab === "general"}
        className={tab === "general" ? "on" : undefined}
        onClick={() => onTab("general")}
      >
        General
      </button>
      <button
        type="button"
        role="tab"
        aria-selected={tab === "advanced"}
        className={tab === "advanced" ? "on" : undefined}
        onClick={() => onTab("advanced")}
      >
        Advanced
        {changed > 0 ? <span className="pill">{changed} changed</span> : null}
      </button>
    </div>
  );
}
