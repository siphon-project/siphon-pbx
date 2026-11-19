// An organisation's ways in, as the operator sees them, with the one thing only an operator can do for an
// organisation that allows its identity provider only while the provider is down: allow every way in
// again. It changes that one setting; the provider's secret and mappings are not shown and not touched.

import { useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { SignInMethods } from "../api/types";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { toast, toastError } from "../components/Toasts";
import { providerOnly } from "../oidc";

/** What the card says of the ways in the organisation allows. */
export function describeMethods(methods: SignInMethods): string {
  if (providerOnly(methods)) return "Its identity provider only. Passwords and passkeys are refused here, whoever asks.";
  const ways = [methods.oidc ? "its identity provider" : null, methods.password ? "passwords" : null, methods.passkey ? "passkeys" : null].filter(
    (way): way is string => way !== null,
  );
  const sentence = ways.length > 1 ? `${ways.slice(0, -1).join(", ")} and ${ways[ways.length - 1]}` : (ways[0] ?? "no way in");
  return `${sentence.charAt(0).toUpperCase()}${sentence.slice(1)}.`;
}

export function SignInCard({ id }: { id: string }) {
  const [methods, setMethods] = useState<SignInMethods | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    try {
      setMethods(await api.operator.organisations.signInMethods(id));
    } catch (error) {
      toastError(error);
    }
  }, [id]);

  useEffect(() => {
    void load();
  }, [load]);

  const allow = async () => {
    setBusy(true);
    try {
      const { changed } = await api.operator.organisations.allowEveryWayIn(id);
      toast(changed ? "Every way in is allowed again" : "Nothing to change");
      await load();
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  const locked = methods !== null && providerOnly(methods);
  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Sign-in</h2>
      </div>
      <p className="muted" style={{ margin: 0 }}>
        How this organisation's people may sign in, as its administrators set it. If it allows its identity provider
        only and the provider is down, nobody can sign in, and this puts passwords and passkeys back. It changes
        that one setting and nothing else; the same is possible from the server with{" "}
        <span className="mono">siphon-pbx reset-sign-in-methods</span>.
      </p>
      {!methods ? (
        <div className="loading">Loading…</div>
      ) : (
        <>
          <div className={locked ? "notice warn" : "notice"}>
            <Icon name={locked ? "warning" : "shield"} />
            <span>{describeMethods(methods)}</span>
          </div>
          <div className="panel-foot">
            <button className="btn" type="button" disabled={busy || !locked} onClick={() => setConfirming(true)}>
              Allow every way in
            </button>
          </div>
        </>
      )}
      {confirming ? (
        <Confirm
          title="Allow every way in again?"
          message="The organisation's people can sign in with a password or a passkey again, beside the identity provider. Its administrators can set it back to the provider only."
          confirm="Allow every way in"
          onConfirm={() => void allow()}
          onClose={() => setConfirming(false)}
        />
      ) : null}
    </div>
  );
}
