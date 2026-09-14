// Who is signed in, and the ways to change the password, set up two-step sign-in, manage passkeys or leave,
// at the foot of the sidebar. An organisation's app and the operator console both show it, so each works the
// same in both.

import { useState } from "react";
import { createPortal } from "react-dom";
import type { PasskeysApi, SecondFactorApi } from "../api/client";
import { avatarTint, initials } from "../format";
import { ChangePassword } from "./ChangePassword";
import { Icon } from "./Icon";
import { Passkeys } from "./Passkeys";
import { toastError } from "./Toasts";
import { TwoStepSignIn } from "./TwoStepSignIn";

/** Ends the session on the server, then signs the browser out whatever it answered: a session the
 *  server could not end is reported, never a reason to stay signed in here. */
export async function endSession(end: () => Promise<unknown>, onSignedOut: () => void): Promise<void> {
  try {
    await end();
  } catch (error) {
    toastError(error);
  }
  onSignedOut();
}

export function SignedIn({
  name,
  email,
  signOut,
  changePassword,
  secondFactor,
  passkeys,
  onSignedOut,
}: {
  name: string;
  email: string;
  signOut: () => Promise<unknown>;
  changePassword: (currentPassword: string, newPassword: string) => Promise<unknown>;
  secondFactor: SecondFactorApi;
  passkeys: PasskeysApi;
  onSignedOut: () => void;
}) {
  const [leaving, setLeaving] = useState(false);
  const [changing, setChanging] = useState(false);
  const [twoStep, setTwoStep] = useState(false);
  const [managingPasskeys, setManagingPasskeys] = useState(false);

  return (
    <div className="signed-in">
      <span className="avatar" style={avatarTint(email)}>
        {initials(name)}
      </span>
      <span className="who">
        <span className="name" title={name}>
          {name}
        </span>
        <span className="email" title={email}>
          {email}
        </span>
      </span>
      <span className="actions">
        <button
          className="ghost"
          type="button"
          title="Change password"
          aria-label="Change password"
          disabled={leaving}
          onClick={() => setChanging(true)}
        >
          <Icon name="key" />
        </button>
        <button
          className="ghost"
          type="button"
          title="Two-step sign-in"
          aria-label="Two-step sign-in"
          disabled={leaving}
          onClick={() => setTwoStep(true)}
        >
          <Icon name="shield" />
        </button>
        <button
          className="ghost"
          type="button"
          title="Passkeys"
          aria-label="Passkeys"
          disabled={leaving}
          onClick={() => setManagingPasskeys(true)}
        >
          <Icon name="passkey" />
        </button>
        <button
          className="ghost"
          type="button"
          title="Sign out"
          aria-label="Sign out"
          disabled={leaving}
          onClick={() => {
            setLeaving(true);
            void endSession(signOut, onSignedOut);
          }}
        >
          <Icon name="signout" />
        </button>
      </span>
      {/* On the page itself, not in the sidebar's small monospaced type. */}
      {changing ? createPortal(<ChangePassword change={changePassword} onClose={() => setChanging(false)} />, document.body) : null}
      {twoStep ? createPortal(<TwoStepSignIn secondFactor={secondFactor} onClose={() => setTwoStep(false)} />, document.body) : null}
      {managingPasskeys
        ? createPortal(<Passkeys passkeys={passkeys} onClose={() => setManagingPasskeys(false)} />, document.body)
        : null}
    </div>
  );
}
