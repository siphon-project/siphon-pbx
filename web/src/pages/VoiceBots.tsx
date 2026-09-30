// Where an organisation keeps its voice bots. A bot is a record with a name of its own, which is what a
// flow's voice block picks it out by; where the bot runs is an attribute of it, not what it is.
//
// Two things this page has to be honest about, because nothing else in the product is:
//   * what leaves the machine — on a call that reaches a voice block, everything the caller says, and the
//     block's instructions. That is a materially bigger disclosure than a prompt's text, and the host it
//     goes to is shown as a fact read off the address rather than as a setting;
//   * that none of it is required — an organisation with no bot is the ordinary state, and a flow's voice
//     blocks then take their unavailable output.
//
// The compatibility rule is said here rather than left for a refusal to explain: a voice block that names
// no bot goes to the organisation's bot while there is exactly one to mean, and to none once there are
// several. That is why adding a second bot can be refused while a live flow leaves a block unsaid, and the
// refusal the server sends names the flows.

import { type FormEvent, useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { VoiceBot } from "../api/types";
import { Field } from "../components/Fields";
import { Icon } from "../components/Icon";
import { Confirm, Modal } from "../components/Modal";
import { Empty, Topbar } from "../components/Page";
import { toast, toastError } from "../components/Toasts";
import { refresh } from "../directory";
import { useViewing, whyReadOnly } from "../view";
import {
  blankVoiceBotForm,
  endpointHost,
  type VoiceBotForm,
  voiceBotForm,
  voiceBotProblems,
  voiceBotSettings,
} from "../voiceBot";

export function VoiceBots() {
  const [bots, setBots] = useState<VoiceBot[] | null>(null);
  const [editing, setEditing] = useState<{ stored: VoiceBot | null } | null>(null);
  const [removing, setRemoving] = useState<VoiceBot | null>(null);

  const load = useCallback(async () => {
    try {
      setBots(await api.voiceBots.list());
    } catch (error) {
      setBots([]);
      toastError(error);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  // The flow editor's bot picker reads the directory, so every write here refreshes that part of it as
  // well as this page's own list. Without it a bot added on this page is missing from the picker until
  // something else reloads the directory.
  const saved = async () => {
    await load();
    await refresh("voiceBots");
  };

  const remove = async (bot: VoiceBot) => {
    try {
      await api.voiceBots.remove(bot.id);
      toast(`“${bot.name}” removed`);
      await saved();
    } catch (error) {
      toastError(error);
    }
  };

  const loaded = bots !== null;

  return (
    <>
      <Topbar
        title="Voice bots"
        note={loaded ? `${bots.length} ${bots.length === 1 ? "bot" : "bots"}` : undefined}
        actions={
          <button className="btn primary" type="button" onClick={() => setEditing({ stored: null })}>
            <Icon name="plus" size={14} strokeWidth={1.8} />
            Add a bot
          </button>
        }
      />
      <div className="page stack">
        <div className="notice info">
          <Icon name="bot" />
          <span>
            Nothing here is required. With no bot, a flow&rsquo;s voice blocks take their unavailable output
            and the rest of the flow runs as it always did. A bot is a name you pick it out by and a
            WebSocket address the media engine dials; with one set up, a call that reaches a voice block
            hands that bot <b>everything the caller says</b> and the block&rsquo;s instructions, and nothing
            else about the call: not their number, not their name. The bot runs the recognition, the model
            and the voice itself, so no key of yours is sent to it.
            <br />
            <br />
            A voice block says which bot takes the call. A block that says none goes to the one bot there is
            while there is exactly one, and to no bot once there are several — so before adding a second bot,
            publish the flows that leave it unsaid with a bot chosen.
          </span>
        </div>

        <div className="card table-card">
          {!loaded ? (
            <div className="loading">Loading…</div>
          ) : bots.length === 0 ? (
            <Empty title="No voice bots yet">
              <span>
                A bot has a name you pick it out by, and a WebSocket address the media engine dials to reach
                it. A flow&rsquo;s voice block names the bot, so a name that says what it is for — the
                after-hours one, the one that takes orders — is worth more than one that says where it runs.
              </span>
            </Empty>
          ) : (
            <table className="table">
              <thead>
                <tr>
                  <th>Bot</th>
                  <th style={{ width: 220 }}>Reached at</th>
                  <th style={{ width: 150 }}>Caller&rsquo;s audio</th>
                  <th style={{ width: 100 }}>Secret</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {bots.map((bot) => (
                  <tr key={bot.id}>
                    <td style={{ fontWeight: 500 }}>{bot.name}</td>
                    <td className="mono faint" style={{ fontSize: 12 }}>
                      {bot.endpoint_host}
                    </td>
                    <td>
                      {/* A bot whose address is neither wss:// nor loopback is refused, so this reads as a
                          fact rather than a warning to act on — and it is still shown, because where a
                          caller's voice goes in the clear is not something to leave unsaid. */}
                      {bot.is_protected ? (
                        <span className="pill ok">protected</span>
                      ) : (
                        <span className="pill crit">in the clear</span>
                      )}
                    </td>
                    <td>
                      {bot.has_secret ? (
                        <span className="pill ok">set</span>
                      ) : (
                        <span className="pill warn">none</span>
                      )}
                    </td>
                    <td className="actions">
                      <button className="link" type="button" onClick={() => setEditing({ stored: bot })}>
                        Change
                      </button>
                      <button
                        className="link danger"
                        style={{ marginLeft: 14 }}
                        type="button"
                        onClick={() => setRemoving(bot)}
                      >
                        Remove
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </div>
      {editing ? (
        <BotEditor stored={editing.stored} onClose={() => setEditing(null)} onSaved={() => void saved()} />
      ) : null}
      {removing ? (
        <Confirm
          title={`Remove “${removing.name}”?`}
          message="Its secret goes with it and cannot be brought back. A flow that names this bot is refused the removal, and says which flows do; a voice block that names no bot goes to the one bot left, or takes its unavailable output once there is none."
          confirm="Remove"
          onConfirm={() => void remove(removing)}
          onClose={() => setRemoving(null)}
        />
      ) : null}
    </>
  );
}

/** Add a bot, or change `stored`. The secret is typed here and never shown back. */
function BotEditor({
  stored,
  onClose,
  onSaved,
}: {
  stored: VoiceBot | null;
  onClose: () => void;
  onSaved: () => void;
}) {
  const [form, setForm] = useState<VoiceBotForm>(() => (stored ? voiceBotForm(stored) : blankVoiceBotForm()));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const update = (changes: Partial<VoiceBotForm>) => setForm((current) => ({ ...current, ...changes }));
  const problems = voiceBotProblems(form, stored?.has_secret ?? false);
  const readOnly = whyReadOnly(useViewing(), stored?.has_secret ?? false);
  const host = endpointHost(form.endpoint);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const settings = voiceBotSettings(form);
      const bot = stored ? await api.voiceBots.update(stored.id, settings) : await api.voiceBots.create(settings);
      toast(stored ? `“${bot.name}” saved` : `“${bot.name}” added`);
      onSaved();
      onClose();
    } catch (failure) {
      // A missing master key (409), a name already taken (409), a second bot refused while a live flow
      // leaves a voice block unsaid (409) or a setting the server refuses (422) is said here, and what was
      // typed stays for another try.
      setError(failure instanceof Error ? failure.message : String(failure));
      setBusy(false);
    }
  };

  return (
    <Modal title={stored ? `Change “${stored.name}”` : "Add a bot"} onClose={onClose} width={560}>
      <form className="stack" onSubmit={submit}>
        {readOnly ? (
          <div className="notice warn">
            <Icon name="warning" />
            <span>{readOnly}</span>
          </div>
        ) : null}
        <Field label="Name" hint="What a flow's voice block picks it out by. Renaming it later changes no flow.">
          <input
            className="input"
            value={form.name}
            onChange={(event) => update({ name: event.target.value })}
            autoFocus
          />
        </Field>
        <Field
          label="Address"
          hint={
            host ? (
              <>
                Everything a caller says on a call that reaches this bot goes to{" "}
                <span className="mono">{host}</span>.
              </>
            ) : (
              "What the media engine dials. wss://, or ws:// only to a loopback address — a caller's voice must not cross a network in clear text."
            )
          }
        >
          <input
            className="input mono"
            placeholder="wss://bot.example.com/stream"
            value={form.endpoint}
            onChange={(event) => update({ endpoint: event.target.value })}
            spellCheck={false}
          />
        </Field>
        <Field
          label={stored?.has_secret ? "Replace the secret" : "Secret"}
          hint={
            stored?.has_secret
              ? "Stored. It never comes back out, so leave this blank to keep it."
              : "This bot presents it when it reads a call's brief and reports what it made of the conversation. Give the same value to the bot. Each bot has its own, and one bot's secret opens nothing of another's."
          }
        >
          <input
            className="input mono"
            type="password"
            autoComplete="new-password"
            placeholder={stored?.has_secret ? "unchanged" : ""}
            value={form.secret}
            onChange={(event) => update({ secret: event.target.value })}
          />
        </Field>
        {error ? (
          <div className="notice crit">
            <Icon name="warning" />
            <span>{error}</span>
          </div>
        ) : null}
        <div className="panel-foot" style={{ marginTop: 4, alignItems: "center" }}>
          <span className="faint" style={{ marginRight: "auto", fontSize: 12.5 }}>
            {problems[0] ?? ""}
          </span>
          <button className="btn" type="button" onClick={onClose}>
            Cancel
          </button>
          <button
            className="btn primary"
            type="submit"
            disabled={busy || problems.length > 0 || readOnly !== null}
            title={readOnly ?? undefined}
          >
            {busy ? "Saving…" : stored ? "Save" : "Add bot"}
          </button>
        </div>
      </form>
    </Modal>
  );
}
