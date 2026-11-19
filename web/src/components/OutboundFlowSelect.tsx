import { Link } from "../router";
import {
  type OrganisationOutbound,
  organisationDefaultHint,
  organisationDefaultLabel,
  outboundFlowChoices,
  useFlows,
} from "../outboundFlows";

/**
 * A picker over the organisation's outbound flows. `value` is the stored flow id, or an empty string for the
 * organisation's own, which the first option names (or says there is none chosen).
 */
export function OutboundFlowSelect({
  value,
  onChange,
  organisation,
  label,
  disabled,
}: {
  value: string;
  onChange: (value: string) => void;
  organisation: OrganisationOutbound;
  label: string;
  disabled?: boolean;
}) {
  const choices = outboundFlowChoices(useFlows() ?? [], value || null);
  return (
    <select
      className="select"
      aria-label={label}
      value={value}
      disabled={disabled}
      onChange={(event) => onChange(event.target.value)}
    >
      <option value="">{organisationDefaultLabel(organisation)}</option>
      {choices.map((choice) => (
        <option key={choice.value} value={choice.value}>
          {choice.label}
        </option>
      ))}
    </select>
  );
}

/** What the organisation's own outbound flow is and where it is chosen, as a line under the picker. */
export function OrganisationOutboundHint({ organisation }: { organisation: OrganisationOutbound }) {
  return (
    <span className="hint">
      {organisationDefaultHint(organisation)} <Link to="/flows">Open the Flows page</Link>
    </span>
  );
}
