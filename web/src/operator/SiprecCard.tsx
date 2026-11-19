// An organisation's SIPREC settings as the operator sets them: always editable here, whatever organisations
// may do themselves, and recorded in the organisation's own audit log as the operator.

import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { SiprecView } from "../api/types";
import { SiprecCard } from "../components/SiprecCard";
import { toastError } from "../components/Toasts";

export function OperatorSiprecCard({ id, domain }: { id: string; domain: string | null }) {
  const [view, setView] = useState<SiprecView | null>(null);

  useEffect(() => {
    let active = true;
    api.operator.organisations.siprec(id).then(
      (loaded) => {
        if (active) setView(loaded);
      },
      (error) => {
        if (active) toastError(error);
      },
    );
    return () => {
      active = false;
    };
  }, [id]);

  return (
    <SiprecCard
      view={view}
      editable
      domain={domain}
      onSave={async (settings) => {
        const written = await api.operator.organisations.setSiprec(id, settings);
        setView(written);
        return written;
      }}
    />
  );
}
