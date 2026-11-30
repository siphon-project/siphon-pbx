// An organisation's allowed web origins as the operator sets them, recorded in the organisation's own audit log
// as the operator.

import { useEffect, useState } from "react";
import { api } from "../api/client";
import type { WebsocketOrigins } from "../api/types";
import { toastError } from "../components/Toasts";
import { WebOriginsCard } from "../components/WebOriginsCard";

export function OperatorWebOriginsCard({ id }: { id: string }) {
  const [view, setView] = useState<WebsocketOrigins | null>(null);

  useEffect(() => {
    let active = true;
    api.operator.organisations.websocketOrigins(id).then(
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
    <WebOriginsCard
      view={view}
      onSave={async (written) => {
        const saved = await api.operator.organisations.setWebsocketOrigins(id, written);
        setView(saved);
        return saved;
      }}
    />
  );
}
