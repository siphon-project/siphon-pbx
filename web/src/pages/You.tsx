// The signed-in user's own page: who they are here, what they may do, the extensions they hold, and the
// ways to change how they sign in. Every user has it; for a member it is half of what there is.

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { AgentLogin, CallForwarding, Extension, LinkStatus, Me, QueueAgents } from "../api/types";
import { CallsIn } from "../components/CallsIn";
import { Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { type Account, AccountActions } from "../components/SignedIn";
import { Confirm, Modal } from "../components/Modal";
import { Field } from "../components/Fields";
import { SpokenLanguageModal } from "../components/SpokenLanguage";
import { avatarTint, initials } from "../format";
import { linkOffer, linkReturn, linkStartUrl, nameProblem } from "../identityLink";
import { oidcErrorMessage } from "../oidc";
import { sectionDescription, sectionLabel } from "../sections";
import { type AgentAction, actionChange, actionLabel, agentActions, agentStatus } from "../agentLogin";

export function You({ me, account }: { me: Me; account: Account }) {
  const user = me.user;
  const [renaming, setRenaming] = useState(false);
  const [speaking, setSpeaking] = useState(false);
  if (!user) return null;
  return (
    <>
      {renaming ? (
        <RenameSelf
          current={user.name}
          onClose={(changed) => {
            setRenaming(false);
            // The name is read once with the session: reload to show it everywhere it appears.
            if (changed) window.location.reload();
          }}
        />
      ) : null}
      {speaking ? (
        <SpokenLanguageModal
          title="Your spoken language"
          current={me.spoken_language}
          save={(tag) => api.setSpokenLanguage(tag)}
          onClose={(changed) => {
            setSpeaking(false);
            // Read once with the session, like the name: reload to show it.
            if (changed) window.location.reload();
          }}
        />
      ) : null}
      <Topbar title="You" note={me.organisation.name} />
      <div className="page stack">
        <div className="card panel stack">
          <div className="row" style={{ gap: 12 }}>
            <span className="avatar" style={avatarTint(user.email)}>
              {initials(user.name)}
            </span>
            <span>
              <span style={{ fontWeight: 600, display: "block" }}>{user.name}</span>
              <span className="mono faint" style={{ fontSize: 12.5 }}>
                {user.email}
              </span>
            </span>
            <button className="link" type="button" style={{ marginLeft: "auto" }} onClick={() => setRenaming(true)}>
              Rename
            </button>
            <span className={user.role === "admin" ? "pill ok" : "pill idle"}>
              {user.role === "admin" ? "Administrator" : "Member"}
            </span>
          </div>
          <p className="muted" style={{ margin: 0 }}>
            {user.role === "admin"
              ? "You set this organisation up: its phones, numbers, call flows and people."
              : "You hear the voicemail of the extensions you hold. An administrator decides which those are."}
          </p>
          {user.role === "member" ? (
            <div>
              <div className="nav-label" style={{ padding: 0, marginBottom: 6 }}>
                Granted to you
              </div>
              {user.sections.length ? (
                <ul className="stack-tight" style={{ margin: 0, paddingLeft: 18 }}>
                  {user.sections.map((section) => (
                    <li key={section}>
                      <span style={{ fontWeight: 500 }}>{sectionLabel(section)}</span>
                      {sectionDescription(section) ? <span className="faint"> {sectionDescription(section)}</span> : null}
                    </li>
                  ))}
                </ul>
              ) : (
                <span className="faint">Nothing beyond your own extensions, voicemail and calls. Ask an administrator for more.</span>
              )}
            </div>
          ) : null}
          <div>
            <div className="nav-label" style={{ padding: 0, marginBottom: 6 }}>
              Your spoken language
            </div>
            {me.spoken_language ? <span className="mono">{me.spoken_language}</span> : <span className="faint">Not set.</span>}
            <button className="link" type="button" style={{ marginLeft: 12 }} onClick={() => setSpeaking(true)}>
              {me.spoken_language ? "Change" : "Set"}
            </button>
            <span className="hint" style={{ display: "block" }}>
              The language you speak on a call, which a call with somebody who speaks another will be translated from.
              Not the language this app shows.
            </span>
          </div>
          <div>
            <div className="nav-label" style={{ padding: 0, marginBottom: 6 }}>
              Your extensions
            </div>
            {user.extensions.length ? (
              <span className="mono">{user.extensions.join(", ")}</span>
            ) : (
              <span className="faint">None yet.</span>
            )}
          </div>
        </div>
        {user.extensions.length ? <YourCalls numbers={user.extensions} /> : null}
        {user.extensions.length ? <YourQueues /> : null}
        <div className="card panel stack">
          <div className="nav-label" style={{ padding: 0 }}>
            Signing in
          </div>
          <AccountActions {...account} />
          <IdentityProviderLink />
        </div>
      </div>
    </>
  );
}

/**
 * Do-not-disturb and forwards for the extensions the signed-in user holds. Read from the extensions list, which
 * shows a member only what they hold; the directory is an administrator's and is not loaded for a member.
 */
function YourCalls({ numbers }: { numbers: string[] }) {
  const [held, setHeld] = useState<Extension[]>([]);
  const load = useCallback(() => {
    api.extensions.list().then(
      (all) => setHeld(all.filter((extension) => numbers.includes(extension.number))),
      toastError,
    );
  }, [numbers]);
  useEffect(load, [load]);

  const replace = (updated: Extension) =>
    setHeld((current) => current.map((extension) => (extension.number === updated.number ? updated : extension)));
  const doNotDisturb = async (extension: Extension, on: boolean) => {
    try {
      replace(await api.extensions.setDoNotDisturb(extension.number, on));
      toast(on ? `Extension ${extension.number} is on do not disturb` : `Extension ${extension.number} takes calls again`);
    } catch (error) {
      toastError(error);
    }
  };
  const withholdCallerId = async (extension: Extension, on: boolean) => {
    try {
      replace(await api.extensions.setWithholdCallerId(extension.number, on));
      toast(on ? `Extension ${extension.number} withholds its number` : `Extension ${extension.number} shows its number`);
    } catch (error) {
      toastError(error);
    }
  };
  const rejectAnonymous = async (extension: Extension, on: boolean) => {
    try {
      replace(await api.extensions.setRejectAnonymous(extension.number, on));
      toast(on ? `Extension ${extension.number} rejects anonymous callers` : `Extension ${extension.number} takes anonymous callers`);
    } catch (error) {
      toastError(error);
    }
  };
  const forwarding = async (extension: Extension, forwards: CallForwarding) => {
    try {
      replace(await api.extensions.setForwarding(extension.number, forwards));
      toast(`Forwards of extension ${extension.number} saved`);
    } catch (error) {
      toastError(error);
    }
  };
  return (
    <>
      {held.map((extension) => (
        <div className="card panel stack" key={extension.number}>
          <div className="nav-label" style={{ padding: 0 }}>
            Extension {extension.number}
          </div>
          <CallsIn
            extension={extension}
            onDoNotDisturb={(on) => void doNotDisturb(extension, on)}
            onWithholdCallerId={(on) => void withholdCallerId(extension, on)}
            onRejectAnonymous={(on) => void rejectAnonymous(extension, on)}
            onForwarding={(forwards) => void forwarding(extension, forwards)}
          />
        </div>
      ))}
    </>
  );
}

/** The longest reason a break takes, as the server counts it (`queue_agents::REASON_MAX_CHARS`). */
const BREAK_REASON_MAX_CHARS = 100;

/**
 * Logging in to the queues the signed-in user's extensions are in, and taking a break from them. The server answers
 * only their own phones (`GET /queues/agents`), so a member sees exactly what they may change; nothing shows when
 * none of their extensions is in a queue.
 */
function YourQueues() {
  const [queues, setQueues] = useState<QueueAgents[]>([]);
  const [pausing, setPausing] = useState<{ queue: QueueAgents["queue"]; agent: AgentLogin } | null>(null);
  useEffect(() => {
    api.queues.agents().then(setQueues, toastError);
  }, []);

  const replace = (queueId: string, updated: AgentLogin) =>
    setQueues((current) =>
      current.map((entry) =>
        entry.queue.id === queueId
          ? {
              ...entry,
              agents: entry.agents.map((agent) => (agent.extension === updated.extension ? updated : agent)),
            }
          : entry,
      ),
    );
  const act = async (queue: QueueAgents["queue"], agent: AgentLogin, action: AgentAction, reason = "") => {
    try {
      replace(queue.id, await api.queues.setAgent(queue.id, agent.extension, actionChange(action, reason)));
      toast(`${actionLabel(action)}: ${queue.name}, extension ${agent.extension}`);
      return true;
    } catch (error) {
      toastError(error);
      return false;
    }
  };

  if (queues.length === 0) return null;
  return (
    <div className="card panel stack">
      {pausing ? (
        <TakeABreak
          queueName={pausing.queue.name}
          onClose={() => setPausing(null)}
          onSubmit={async (reason) => {
            if (await act(pausing.queue, pausing.agent, "pause", reason)) setPausing(null);
          }}
        />
      ) : null}
      <div className="nav-label" style={{ padding: 0 }}>
        Your queues
      </div>
      <span className="hint">
        A queue offers you its callers while you are in it. A break keeps your place and stops the offers until you end
        it; calls straight to your extension still reach you.
      </span>
      {queues.flatMap((entry) =>
        entry.agents.map((agent) => {
          const status = agentStatus(agent);
          return (
            <div className="row" style={{ gap: 12, flexWrap: "wrap" }} key={`${entry.queue.id}:${agent.extension}`}>
              <span style={{ fontWeight: 500, minWidth: 140 }}>{entry.queue.name}</span>
              <span className="mono faint">{agent.extension}</span>
              <span className={`pill ${status.tone}`}>{status.label}</span>
              <span style={{ marginLeft: "auto", display: "flex", gap: 8 }}>
                {agentActions(agent).map((action) => (
                  <button
                    key={action}
                    className="btn"
                    type="button"
                    onClick={() =>
                      action === "pause" ? setPausing({ queue: entry.queue, agent }) : void act(entry.queue, agent, action)
                    }
                  >
                    {actionLabel(action)}
                  </button>
                ))}
              </span>
            </div>
          );
        }),
      )}
    </div>
  );
}

/** Ask for a break's optional reason, which is only stored and shown. */
function TakeABreak({
  queueName,
  onClose,
  onSubmit,
}: {
  queueName: string;
  onClose: () => void;
  onSubmit: (reason: string) => Promise<void>;
}) {
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    await onSubmit(reason);
    setBusy(false);
  };
  return (
    <Modal title={`Take a break from ${queueName}`} onClose={onClose}>
      <form className="stack" onSubmit={submit}>
        <Field label="Reason" hint="Optional. Shown to whoever manages the queue, and gone when the break ends.">
          <input
            className="input"
            value={reason}
            maxLength={BREAK_REASON_MAX_CHARS}
            onChange={(event) => setReason(event.target.value)}
            autoFocus
          />
        </Field>
        <div className="panel-foot">
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy}>
            Take a break
          </button>
        </div>
      </form>
    </Modal>
  );
}

/** Link the account to the organisation's identity provider, or unlink it. The provider sends the browser
 *  back to `/you?link=<state>` (or `?link_error=<code>`), and the link is finished from this session. */
function IdentityProviderLink() {
  const [status, setStatus] = useState<LinkStatus | null>(null);
  const [unlinking, setUnlinking] = useState(false);

  const load = useCallback(() => {
    api.identityLink.status().then(setStatus, toastError);
  }, []);
  useEffect(() => {
    const returned = linkReturn(window.location.search);
    if (returned.state || returned.error) {
      // Cleared first, so a reload does not try the same answer again.
      window.history.replaceState(null, "", `${window.location.pathname}${returned.rest}`);
    }
    if (returned.error) toastError(new Error(oidcErrorMessage(returned.error)));
    if (returned.state) {
      api.identityLink.complete(returned.state).then(
        (linked) => {
          setStatus(linked);
          toast("Your account is linked to the identity provider");
        },
        (error) => {
          toastError(error);
          load();
        },
      );
    } else {
      load();
    }
  }, [load]);

  if (!status || (!status.linked && !status.offered)) return null;
  const offer = linkOffer(status);
  const unlink = async () => {
    try {
      setStatus(await api.identityLink.unlink());
      toast("Your account is no longer linked to the identity provider");
    } catch (error) {
      toastError(error);
      load();
    }
  };
  return (
    <div className="stack-tight">
      <div className="nav-label" style={{ padding: 0 }}>
        Identity provider
      </div>
      {status.linked ? (
        <span className="muted">
          You sign in through your organisation's identity provider.
          {offer.unlinkBlocked ? " It is your only way in that the organisation allows, so it cannot be unlinked." : ""}
        </span>
      ) : (
        <span className="muted">
          If your identity provider uses a different address from this account's, link it here so signing in through
          it reaches this account and does not make a second one.
        </span>
      )}
      <div className="row">
        {offer.canLink ? (
          <a className="btn" href={linkStartUrl()}>
            Link sign-in through the identity provider
          </a>
        ) : null}
        {status.linked ? (
          <button className="btn" type="button" disabled={!offer.canUnlink} onClick={() => setUnlinking(true)}>
            Unlink
          </button>
        ) : null}
      </div>
      {unlinking ? (
        <Confirm
          title="Unlink the identity provider?"
          message="You will sign in with your password or a passkey instead. You can link it again later."
          confirm="Unlink"
          onConfirm={() => void unlink()}
          onClose={() => setUnlinking(false)}
        />
      ) : null}
    </div>
  );
}

function RenameSelf({ current, onClose }: { current: string; onClose: (changed: boolean) => void }) {
  const [name, setName] = useState(current);
  const [busy, setBusy] = useState(false);
  const problem = nameProblem(name);
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (problem) return;
    setBusy(true);
    try {
      await api.rename(name.trim());
      toast("Name changed");
      onClose(true);
    } catch (error) {
      toastError(error);
      setBusy(false);
    }
  };
  return (
    <Modal title="Rename yourself" onClose={() => onClose(false)}>
      <form className="stack" onSubmit={submit}>
        <Field label="Name" hint="How your name shows to the rest of the organisation.">
          <input className="input" value={name} onChange={(event) => setName(event.target.value)} autoFocus />
        </Field>
        <div className="panel-foot">
          <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
            {problem ?? ""}
          </span>
          <button className="btn" type="button" onClick={() => onClose(false)}>
            Cancel
          </button>
          <button className="btn primary" type="submit" disabled={busy || problem !== null}>
            Save
          </button>
        </div>
      </form>
    </Modal>
  );
}
