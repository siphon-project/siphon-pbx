// The wide trunk networks the operator exempts from the SIP abuse controls, on the Security page. An
// organisation's narrow trunk network is exempt as entered; a wider one waits here for an approval, and keeps
// routing to its trunk meanwhile.

import { useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { CarrierNetworks } from "../api/types";
import { exemptWithoutApproval, waitingNetworks } from "../carrierNetworks";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { toast, toastError } from "../components/Toasts";
import { day } from "../format";

export function CarrierNetworksCard() {
  const [status, setStatus] = useState<CarrierNetworks | null>(null);
  const [busy, setBusy] = useState(false);
  const [withdrawing, setWithdrawing] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      setStatus(await api.operator.security.carrierNetworks());
    } catch (failure) {
      toastError(failure);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  if (!status) {
    return (
      <div className="card panel">
        <div className="loading">Loading…</div>
      </div>
    );
  }

  const act = async (action: () => Promise<unknown>, done: string) => {
    setBusy(true);
    try {
      await action();
      toast(done);
      await load();
    } catch (failure) {
      toastError(failure);
    } finally {
      setBusy(false);
    }
  };

  const waiting = waitingNetworks(status.awaiting);

  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Carrier networks</h2>
      </div>
      <p className="muted" style={{ margin: 0 }}>
        A trunk&apos;s networks are exempt from the SIP ban list, rate limit, scanner block and blocklist feed for the
        whole server, since a carrier cannot clear a ban on itself.{" "}
        {exemptWithoutApproval(status.exempt_ipv4_prefix, status.exempt_ipv6_prefix)} A wider one is exempt only once
        you approve it here; until then its calls still reach its trunk.
      </p>
      <div className="notice info">
        <Icon name="shield" />
        <span>
          An approval or a withdrawal takes effect the next time the stack is brought up (docker compose up -d), which
          has the SIP service reload its configuration without dropping calls or registrations.
        </span>
      </div>
      <div className="stack-tight">
        <h3 style={{ margin: 0 }}>Waiting for approval</h3>
        {waiting.length === 0 ? (
          <span className="faint">No trunk network is waiting.</span>
        ) : (
          <table className="table">
            <thead>
              <tr>
                <th>Network</th>
                <th>Named by</th>
                <th style={{ width: 110 }} />
              </tr>
            </thead>
            <tbody>
              {waiting.map((entry) => (
                <tr key={entry.network}>
                  <td className="mono">{entry.network}</td>
                  <td>
                    {entry.trunks.map((trunk) => (
                      <div key={`${trunk.organisation}/${trunk.trunk}`}>
                        {trunk.organisation} <span className="faint">· {trunk.trunk}</span>
                      </div>
                    ))}
                  </td>
                  <td style={{ textAlign: "right" }}>
                    <button
                      className="btn small"
                      type="button"
                      disabled={busy}
                      onClick={() =>
                        void act(
                          () => api.operator.security.approveCarrierNetwork(entry.network),
                          `${entry.network} approved`,
                        )
                      }
                    >
                      Approve
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
      <div className="stack-tight">
        <h3 style={{ margin: 0 }}>Approved</h3>
        {status.approved.length === 0 ? (
          <span className="faint">Nothing approved.</span>
        ) : (
          <table className="table">
            <thead>
              <tr>
                <th>Network</th>
                <th>Approved</th>
                <th style={{ width: 110 }} />
              </tr>
            </thead>
            <tbody>
              {status.approved.map((approval) => (
                <tr key={approval.network}>
                  <td className="mono">{approval.network}</td>
                  <td>
                    {day(approval.approved_at)} <span className="faint">· {approval.approved_by}</span>
                  </td>
                  <td style={{ textAlign: "right" }}>
                    <button
                      className="btn small"
                      type="button"
                      disabled={busy}
                      onClick={() => setWithdrawing(approval.network)}
                    >
                      Withdraw
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
      {withdrawing ? (
        <Confirm
          title={`Withdraw ${withdrawing}?`}
          message="From the next docker compose up -d, the trunk networks within it can be banned and rate limited again like any other address. Calls from them still reach their trunks."
          confirm="Withdraw"
          onConfirm={() =>
            void act(() => api.operator.security.withdrawCarrierNetwork(withdrawing), `${withdrawing} withdrawn`)
          }
          onClose={() => setWithdrawing(null)}
        />
      ) : null}
    </div>
  );
}
