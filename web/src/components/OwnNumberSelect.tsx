import { numberChoices, useOwnNumbers } from "../ownNumbers";

/**
 * A picker over the organisation's own numbers. `value` is the stored number, or an empty string for none;
 * a stored number that is not one of them is still shown, marked, so what an old setting says is not hidden.
 * `none` names the choice that leaves it unset, and is left out where a number is required.
 */
export function OwnNumberSelect({
  value,
  onChange,
  none,
  label,
  disabled,
}: {
  value: string;
  onChange: (value: string) => void;
  none?: string;
  label: string;
  disabled?: boolean;
}) {
  const own = useOwnNumbers();
  const choices = numberChoices(own, value || null);
  return (
    <select
      className="select mono"
      aria-label={label}
      value={value}
      disabled={disabled}
      onChange={(event) => onChange(event.target.value)}
    >
      {none !== undefined ? <option value="">{none}</option> : value === "" ? <option value="">Choose a number</option> : null}
      {choices.map((choice) => (
        <option key={choice.value} value={choice.value}>
          {choice.label}
        </option>
      ))}
    </select>
  );
}
