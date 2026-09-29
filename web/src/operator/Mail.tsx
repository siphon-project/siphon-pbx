// The instance's default mail server: what mail leaves through for every organisation that has not set a
// server of its own.

import { useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { MailTransport } from "../api/types";
import { Icon } from "../components/Icon";
import { MailServer } from "../components/MailServer";
import { Topbar } from "../components/Page";
import { toastError } from "../components/Toasts";
import { serverAddress } from "../mail";

export function MailPage() {
  const [stored, setStored] = useState<MailTransport | null | undefined>(undefined);

  const load = useCallback(async () => {
    try {
      setStored(await api.operator.mail.get());
    } catch (error) {
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  return (
    <>
      <Topbar title="Mail" />
      <div className="page">
        {stored === undefined ? (
          <div className="loading">Loading…</div>
        ) : (
          <div className="card panel stack" style={{ maxWidth: 720 }}>
            <div className="panel-head">
              <h2>Default mail server</h2>
            </div>
            <div className={`notice ${stored ? "" : "warn"}`}>
              <Icon name={stored ? "mail" : "warning"} />
              <span>
                {stored ? (
                  <>
                    Mail leaves through <span className="mono">{serverAddress(stored)}</span> as{" "}
                    <span className="mono">{stored.from_address}</span>, for every organisation without a server
                    of its own. An organisation that sets one sends through that instead, and sees this
                    server&rsquo;s address and sender, never its user name or password.
                  </>
                ) : (
                  <>
                    No default is set, so only organisations with a server of their own can send mail.
                  </>
                )}
              </span>
            </div>
            <MailServer
              stored={stored}
              readOnly={null}
              canSetPassword
              canRemove
              save={async (settings) => setStored(await api.operator.mail.set(settings))}
              remove={async () => {
                await api.operator.mail.remove();
                setStored(null);
              }}
              sendTest={api.operator.mail.test}
              removeMessage="Organisations without a server of their own will not be able to send mail."
              testable={stored !== null}
            />
          </div>
        )}
      </div>
    </>
  );
}
