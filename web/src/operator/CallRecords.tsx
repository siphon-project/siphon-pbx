// Call records across every organisation: the frozen records, newest first, from the operator's pull route,
// optionally of one organisation. The organisation choice is the API's own filter (`organisation`), so it
// reads that organisation's records from the start; the date and outcome controls narrow what is loaded.

import { useEffect, useState } from "react";

import { api } from "../api/client";
import type { OrganisationRecord } from "../api/types";
import { toastError } from "../components/Toasts";
import { CdrBrowser } from "../pages/CallRecords";

/** Read a page of the operator's records. A module's own function, so the list does not re-read each render. */
const readRecords = (query: string) => api.operator.cdrs.list(query);

export function OperatorCallRecords() {
  const [organisations, setOrganisations] = useState<OrganisationRecord[] | null>(null);
  const [organisation, setOrganisation] = useState("");

  useEffect(() => {
    let active = true;
    api.operator.organisations.list().then(
      (loaded) => {
        if (active) setOrganisations(loaded);
      },
      (error) => {
        if (active) toastError(error);
      },
    );
    return () => {
      active = false;
    };
  }, []);

  return (
    <CdrBrowser
      list={readRecords}
      organisation={organisation === "" ? undefined : organisation}
      operator
      filterBar={
        <select
          className="select"
          value={organisation}
          aria-label="Organisation"
          onChange={(event) => setOrganisation(event.target.value)}
        >
          <option value="">Every organisation</option>
          {(organisations ?? []).map((candidate) => (
            <option key={candidate.id} value={candidate.id}>
              {candidate.name}
            </option>
          ))}
        </select>
      }
    />
  );
}
