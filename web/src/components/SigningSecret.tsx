// The signing secret, shown the one time the server gives it. It is not stored anywhere in the browser: it is
// in this component's props until the administrator dismisses it, and the server cannot show it again.

import { Icon } from "./Icon";

export function SigningSecret({
  secret,
  onDismiss,
  what = "upload",
}: {
  secret: string;
  onDismiss: () => void;
  /** What is signed, in the singular: "upload", or "announcement request". */
  what?: string;
}) {
  return (
    <div className="notice warn">
      <Icon name="key" />
      <div className="stack-tight">
        <span>
          <b>The signing secret, shown once.</b> Give it to the receiver now: it checks every {what}&rsquo;s
          signature with it, and it cannot be shown again (a new one can be made, which stops the old one
          verifying).
        </span>
        <span className="mono" style={{ wordBreak: "break-all", userSelect: "all" }}>
          {secret}
        </span>
        <span>
          <button
            className="btn"
            type="button"
            onClick={() => void navigator.clipboard?.writeText(secret)}
          >
            Copy
          </button>{" "}
          <button className="btn" type="button" onClick={onDismiss}>
            I have copied it
          </button>
        </span>
      </div>
    </div>
  );
}
