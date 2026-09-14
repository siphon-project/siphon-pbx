// Who is signed in, and the way out, at the foot of the sidebar. An organisation's app and the
// operator console both show it, so signing out looks and works the same in each.

import { useState } from "react";
import { avatarTint, initials } from "../format";
import { Icon } from "./Icon";
import { toastError } from "./Toasts";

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
  onSignedOut,
}: {
  name: string;
  email: string;
  signOut: () => Promise<unknown>;
  onSignedOut: () => void;
}) {
  const [leaving, setLeaving] = useState(false);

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
    </div>
  );
}
