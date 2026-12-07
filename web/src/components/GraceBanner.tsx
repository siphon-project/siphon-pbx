// The notice over every page while an account that must have a second factor still has time to set one up.
// Dismissed for the rest of the session only (the caller keeps that, so it outlasts a page change): it is back after the next sign-in, until
// a factor is set up.

import { useState } from "react";
import type { SecondFactorApi } from "../api/client";
import type { SecondFactorRequirement } from "../api/types";
import { graceNotice } from "../secondFactorStanding";
import { Icon } from "./Icon";
import { TwoStepSignIn } from "./TwoStepSignIn";

export function GraceBanner({
  requirement,
  secondFactor,
  onDismiss,
  onChanged,
}: {
  requirement: SecondFactorRequirement | null | undefined;
  secondFactor: SecondFactorApi;
  onDismiss: () => void;
  /** The two-step dialog was closed: the session is read again, which ends the notice once a factor is on. */
  onChanged: () => void;
}) {
  const [opened, setOpened] = useState(false);
  const notice = graceNotice(requirement);
  if (notice === null) return null;
  return (
    <>
      <div className="view-banner" role="status">
        <Icon name="shield" size={16} strokeWidth={1.6} />
        <span className="view-banner-text">{notice}</span>
        <button className="btn" type="button" style={{ marginLeft: "auto" }} onClick={() => setOpened(true)}>
          Set up
        </button>
        <button className="btn" type="button" onClick={onDismiss}>
          Not now
        </button>
      </div>
      {opened ? (
        <TwoStepSignIn
          secondFactor={secondFactor}
          onClose={() => {
            setOpened(false);
            onChanged();
          }}
        />
      ) : null}
    </>
  );
}
