import { outboundFlowChoices, useFlows } from "../outboundFlows";

/**
 * A picker over the organisation's outbound flows. `value` is the stored flow id, or an empty string for the
 * organisation's own; `none` names that empty choice.
 */
export function OutboundFlowSelect({
  value,
  onChange,
  none,
  label,
  disabled,
}: {
  value: string;
  onChange: (value: string) => void;
  none: string;
  label: string;
  disabled?: boolean;
}) {
  const choices = outboundFlowChoices(useFlows(), value || null);
  return (
    <select
      className="select"
      aria-label={label}
      value={value}
      disabled={disabled}
      onChange={(event) => onChange(event.target.value)}
    >
      <option value="">{none}</option>
      {choices.map((choice) => (
        <option key={choice.value} value={choice.value}>
          {choice.label}
        </option>
      ))}
    </select>
  );
}
