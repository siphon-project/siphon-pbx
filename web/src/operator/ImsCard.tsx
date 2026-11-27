// An organisation served through an IMS core: its IMS domain, and which of its extensions an S-CSCF hands
// calls over for, at which public identity. The operator's alone, because a binding decides whose flow a
// call for that identity runs. The subscribers themselves are provisioned on the IMS side; this only
// references their identities.

import { type FormEvent, useEffect, useState } from "react";
import { api } from "../api/client";
import type { ImsLine, OrganisationRecord } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { toast, toastError } from "../components/Toasts";
import { toHostname } from "../hostname";
import { toConferenceFactory, toImpi, toImpu } from "../ims";

const EXTENSION = /^[1-9][0-9]{1,5}$/;

export function ImsCard({
  id,
  record,
  onRecord,
}: {
  id: string;
  record: OrganisationRecord;
  onRecord: (updated: OrganisationRecord) => void;
}) {
  const [domain, setDomain] = useState(record.ims_domain ?? "");
  const [lines, setLines] = useState<ImsLine[] | null>(null);
  const [extension, setExtension] = useState("");
  const [impu, setImpu] = useState("");
  const [impi, setImpi] = useState("");
  const [pcscf, setPcscf] = useState(record.ims_pcscf ?? "");
  const [factory, setFactory] = useState(record.conference_factory_uri ?? "");
  const [busy, setBusy] = useState<"domain" | "pcscf" | "factory" | "line" | null>(null);

  useEffect(() => setDomain(record.ims_domain ?? ""), [record.ims_domain]);
  useEffect(() => setPcscf(record.ims_pcscf ?? ""), [record.ims_pcscf]);
  useEffect(() => setFactory(record.conference_factory_uri ?? ""), [record.conference_factory_uri]);

  useEffect(() => {
    let active = true;
    api.operator.organisations.imsLines(id).then(
      (loaded) => {
        if (active) setLines(loaded);
      },
      (error) => {
        if (active) toastError(error);
      },
    );
    return () => {
      active = false;
    };
  }, [id]);

  const domainValue = domain.trim() ? toHostname(domain) : null;
  const invalidDomain = domain.trim() !== "" && domainValue === null;
  const domainChanged = !invalidDomain && domainValue !== record.ims_domain;
  const pcscfValue = pcscf.trim() ? toHostname(pcscf) : null;
  const invalidPcscf = pcscf.trim() !== "" && pcscfValue === null;
  const pcscfChanged = !invalidPcscf && pcscfValue !== record.ims_pcscf;
  const factoryValue = factory.trim() ? toConferenceFactory(factory) : null;
  const invalidFactory = factory.trim() !== "" && factoryValue === null;
  const factoryChanged = !invalidFactory && factoryValue !== record.conference_factory_uri;
  const identity = impu.trim() ? toImpu(impu) : null;
  const deskIdentity = impi.trim() ? toImpi(impi) : null;
  const invalidImpi = impi.trim() !== "" && deskIdentity === null;
  const canBind = EXTENSION.test(extension.trim()) && identity !== null && !invalidImpi;

  const savePcscf = async () => {
    setBusy("pcscf");
    try {
      onRecord(await api.operator.organisations.setImsPcscf(id, pcscfValue));
      toast(pcscfValue ? `Desk phones register through ${pcscfValue}` : "P-CSCF removed");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(null);
    }
  };

  const saveFactory = async () => {
    setBusy("factory");
    try {
      onRecord(await api.operator.organisations.setConferenceFactoryUri(id, factoryValue));
      toast(factoryValue ? `Calls to ${factoryValue} go to the IMS unchanged` : "Conference factory removed");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(null);
    }
  };

  const saveDomain = async () => {
    setBusy("domain");
    try {
      onRecord(await api.operator.organisations.setImsDomain(id, domainValue));
      toast(domainValue ? `IMS domain set to ${domainValue}` : "IMS domain removed");
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(null);
    }
  };

  const bind = async (event: FormEvent) => {
    event.preventDefault();
    if (!canBind || !identity) return;
    setBusy("line");
    try {
      const bound = await api.operator.organisations.bindImsLine(id, extension.trim(), identity, deskIdentity);
      setLines((current) =>
        [...(current ?? []).filter((line) => line.extension !== bound.extension), bound].sort(
          (left, right) => left.extension.length - right.extension.length || left.extension.localeCompare(right.extension),
        ),
      );
      setExtension("");
      setImpu("");
      setImpi("");
      toast(`${bound.extension} is reached at ${bound.impu}`);
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(null);
    }
  };

  const unbind = async (line: ImsLine) => {
    try {
      await api.operator.organisations.unbindImsLine(id, line.extension);
      setLines((current) => (current ?? []).filter((kept) => kept.extension !== line.extension));
      toast(`${line.extension} is no longer reached through the IMS`);
    } catch (error) {
      toastError(error);
    }
  };

  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>IMS</h2>
      </div>
      <p className="muted" style={{ margin: 0 }}>
        For an organisation whose phones are IMS subscribers. The S-CSCF hands their calls to this PBX, which runs
        the organisation's flows and rings each extension back through the IMS at the identity bound to it.
      </p>
      <Field
        label="IMS domain"
        hint={invalidDomain ? "A name such as ims.example.com, without a port or a path." : "May be shared by several organisations."}
      >
        <input
          className={invalidDomain ? "input mono invalid" : "input mono"}
          placeholder="ims.example.com"
          value={domain}
          onChange={(event) => setDomain(event.target.value)}
          spellCheck={false}
        />
      </Field>
      <div className="panel-foot">
        <button className="btn" type="button" disabled={!domainChanged || busy === "domain"} onClick={() => void saveDomain()}>
          {busy === "domain" ? "Saving…" : !domainChanged ? "Saved" : domainValue ? "Save domain" : "Remove domain"}
        </button>
      </div>
      <Field
        label="Internet P-CSCF"
        hint={
          invalidPcscf
            ? "A name such as pcscf.example.com: the phone checks its certificate against it."
            : "Where desk phones with an IMS identity register, over TLS."
        }
      >
        <input
          className={invalidPcscf ? "input mono invalid" : "input mono"}
          placeholder="pcscf.example.com"
          value={pcscf}
          onChange={(event) => setPcscf(event.target.value)}
          spellCheck={false}
        />
      </Field>
      <div className="panel-foot">
        <button className="btn" type="button" disabled={!pcscfChanged || busy === "pcscf"} onClick={() => void savePcscf()}>
          {busy === "pcscf" ? "Saving…" : !pcscfChanged ? "Saved" : pcscfValue ? "Save P-CSCF" : "Remove P-CSCF"}
        </button>
      </div>
      <Field
        label="Conference factory URI"
        hint={
          invalidFactory
            ? "A SIP URI such as sip:conf-factory@ims.example.com."
            : "Where a handset's conference request is sent. A call to it goes back to the IMS unchanged. Matched on scheme, user and host."
        }
      >
        <input
          className={invalidFactory ? "input mono invalid" : "input mono"}
          placeholder="sip:conf-factory@ims.example.com"
          value={factory}
          onChange={(event) => setFactory(event.target.value)}
          spellCheck={false}
        />
      </Field>
      <div className="panel-foot">
        <button className="btn" type="button" disabled={!factoryChanged || busy === "factory"} onClick={() => void saveFactory()}>
          {busy === "factory" ? "Saving…" : !factoryChanged ? "Saved" : factoryValue ? "Save factory" : "Remove factory"}
        </button>
      </div>
      {lines === null ? (
        <span className="muted">Loading…</span>
      ) : lines.length ? (
        <div className="stack-tight">
          {lines.map((line) => (
            <div key={line.extension} className="list-row">
              <Icon name="person" size={15} />
              <span className="mono">{line.extension}</span>
              <span className="mono muted">{line.impu}</span>
              {line.desk_impi ? <span className="mono muted">desk {line.desk_impi}</span> : null}
              {line.desk_impi && !line.desk_impi_derived ? (
                <span className="hint" role="note">
                  Not the identity the IMS derives from {line.impu}: needs a phone that sends Authorization in its
                  first REGISTER, so no Linphone link is issued for it.
                </span>
              ) : null}
              <button className="link danger" type="button" style={{ marginLeft: "auto" }} onClick={() => void unbind(line)}>
                Unbind
              </button>
            </div>
          ))}
        </div>
      ) : (
        <span className="muted">No extension is reached through the IMS.</span>
      )}
      <form className="stack-tight" onSubmit={bind}>
        <div className="row">
          <input
            className="input mono"
            style={{ maxWidth: "8rem" }}
            placeholder="201"
            value={extension}
            onChange={(event) => setExtension(event.target.value)}
            aria-label="Extension"
            inputMode="numeric"
          />
          <input
            className={impu.trim() && !identity ? "input mono invalid" : "input mono"}
            placeholder="sip:+15550100@ims.example.com"
            value={impu}
            onChange={(event) => setImpu(event.target.value)}
            aria-label="IMS public identity"
            spellCheck={false}
          />
          <input
            className={invalidImpi ? "input mono invalid" : "input mono"}
            placeholder="desk private identity (default: derived)"
            value={impi}
            onChange={(event) => setImpi(event.target.value)}
            aria-label="Desk phone private identity"
            spellCheck={false}
          />
          <button className="btn" type="submit" disabled={!canBind || busy === "line"}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            Bind
          </button>
        </div>
        {impu.trim() && !identity ? <span className="hint">A SIP identity such as sip:+15550100@ims.example.com.</span> : null}
      </form>
    </div>
  );
}
