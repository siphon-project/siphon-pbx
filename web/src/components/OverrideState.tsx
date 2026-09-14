// An override's state in the same words everywhere: normal in green, override in red.

/** What an override's state is called. */
export function stateName(on: boolean): string {
  return on ? "override" : "normal";
}

export function OverrideState({ on }: { on: boolean }) {
  return (
    <span className={on ? "pill crit" : "pill ok"}>
      <span className="dot" style={{ background: on ? "var(--crit)" : "var(--ok)" }} />
      {stateName(on)}
    </span>
  );
}
