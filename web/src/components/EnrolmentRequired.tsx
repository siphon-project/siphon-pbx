// The only screen of a session that must set up a second factor before anything else: an organisation's user
// or an operator whose grace has run out. It says why, offers an authenticator app or a passkey, and signs
// out. It makes no other call: everything else the app loads is refused to this session.

import { useState } from "react";
import type { PasskeysApi, SecondFactorApi } from "../api/client";
import { type Subject, enrolmentReason } from "../secondFactorStanding";
import { Brand } from "./Brand";
import { Icon } from "./Icon";
import { Passkeys } from "./Passkeys";
import { endSession } from "./SignedIn";
import { TwoStepSignIn } from "./TwoStepSignIn";

type Dialog = "two-step" | "passkeys";

export function EnrolmentRequired({
  subject,
  name,
  email,
  secondFactor,
  passkeys,
  signOut,
  onSignedOut,
  onChecked,
}: {
  subject: Subject;
  name: string;
  email: string;
  secondFactor: SecondFactorApi;
  passkeys: PasskeysApi;
  signOut: () => Promise<unknown>;
  onSignedOut: () => void;
  /** Called when a dialog closes: reads the session again, which lets the account in once it has a factor. */
  onChecked: () => Promise<void>;
}) {
  const [opened, setOpened] = useState<Dialog | null>(null);
  const [leaving, setLeaving] = useState(false);
  const close = () => {
    setOpened(null);
    void onChecked();
  };

  return (
    <div className="center">
      <div className="card auth-card stack">
        <Brand />
        <div>
          <h1 style={{ fontSize: 20 }}>Set up two-step sign-in</h1>
          <p className="muted" style={{ margin: "4px 0 0" }}>
            {enrolmentReason(subject)}
          </p>
        </div>
        <div className="notice warn">
          <Icon name="lock" />
          <span>
            Signed in as {name} ({email}). Nothing else is available until one is set up.
          </span>
        </div>
        <div className="stack-tight">
          <button className="btn primary" type="button" disabled={leaving} onClick={() => setOpened("two-step")}>
            <Icon name="shield" />
            Set up an authenticator app
          </button>
          <button className="btn" type="button" disabled={leaving} onClick={() => setOpened("passkeys")}>
            <Icon name="passkey" />
            Add a passkey
          </button>
        </div>
        <div className="panel-foot">
          <button
            className="btn"
            type="button"
            disabled={leaving}
            onClick={() => {
              setLeaving(true);
              void endSession(signOut, onSignedOut);
            }}
          >
            <Icon name="signout" />
            Sign out
          </button>
        </div>
      </div>
      {opened === "two-step" ? <TwoStepSignIn secondFactor={secondFactor} onClose={close} /> : null}
      {opened === "passkeys" ? <Passkeys passkeys={passkeys} onClose={close} enrolling /> : null}
    </div>
  );
}
