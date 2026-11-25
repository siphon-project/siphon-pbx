// The flow every default flow is made from. The operator picks an organisation's live catch-all flow as the
// template (a snapshot, not a link), clears it to go back to the built-in default, and replaces one
// organisation's default flow with it. A flow that cannot mean the same in every organisation is refused with
// every reason, each naming the block, so the operator can fix them all in one pass.

import { useEffect, useState } from "react";
import { ApiError, api } from "../api/client";
import type {
  ClaimedBy,
  DefaultFlowTemplate,
  OrganisationRecord,
  ReplacedDefaultFlow,
  TemplateRefusal,
} from "../api/types";
import { Icon } from "../components/Icon";
import { Confirm } from "../components/Modal";
import { toast, toastError } from "../components/Toasts";
import { Field } from "../components/Fields";
import { day } from "../format";

/** How each refusal code is titled in the list. */
export const REFUSAL_TITLES: Record<string, string> = {
  no_entry: "No entry block",
  several_entries: "More than one entry block",
  outbound_entry: "Outbound entry",
  not_catch_all: "Entry does not take the catch-all",
  numbers_claimed: "Entry names numbers",
  foreign_announcement_endpoint: "Announcement endpoint is not the operator's",
  foreign_prompt: "Prompt is not the recording notice",
  bot_named: "Voice block names a bot",
  names_extension: "Names an extension",
  names_mailbox: "Names a mailbox",
  names_schedule: "Names a schedule",
  names_toggle: "Names a toggle",
  names_queue: "Names a queue",
  names_trunk: "Names a trunk",
  names_flow: "Names another flow",
  names_transfer_destination: "Names a transfer destination",
  names_organisation: "Holds the organisation's name",
  does_not_validate: "Does not validate",
};

/** What to say next to a refusal that has a known way out. */
export const PLACEHOLDER_HINT =
  "Write {organisation} where the organisation's name belongs, and each organisation's own name is put there.";

export const NO_BOT_HINT =
  "A default flow reaches the operator's voice bot, so set one under “The voice bot every organisation may reach” first.";

/** The first eight characters of a digest, which is what is read and compared on screen. */
export function shortDigest(sha256: string): string {
  return sha256.slice(0, 8);
}

/** Every reason a 422 `template_refused` listed; empty for any other error, so a caller can tell them apart. */
export function templateRefusals(error: unknown): TemplateRefusal[] {
  if (!(error instanceof ApiError) || error.code !== "template_refused") return [];
  const reasons = (error.body as { error?: { reasons?: unknown } } | null)?.error?.reasons;
  if (!Array.isArray(reasons)) return [];
  return reasons.filter(
    (reason): reason is TemplateRefusal =>
      typeof reason === "object" && reason !== null && typeof (reason as TemplateRefusal).message === "string",
  );
}

/** Whether the refusal is the one the operator fixes by setting the deployment's voice bot. */
export function lacksVoiceBot(error: unknown): boolean {
  return error instanceof ApiError && error.status === 409 && error.code === "no_deployment_voice_bot";
}

/** The refusals as a list, each with its block and why; the placeholder hint once, where it applies. */
export function RefusalList({ refusals }: { refusals: TemplateRefusal[] }) {
  return (
    <div className="notice warn" role="alert">
      <Icon name="warning" />
      <div className="stack">
        <strong>
          This flow cannot be the template ({refusals.length} {refusals.length === 1 ? "reason" : "reasons"})
        </strong>
        <ul style={{ margin: 0, paddingLeft: 18 }}>
          {refusals.map((refusal, index) => (
            <li key={`${refusal.code}-${refusal.node ?? "flow"}-${index}`}>
              <strong>{REFUSAL_TITLES[refusal.code] ?? refusal.code}</strong>
              {refusal.node ? (
                <>
                  {" "}
                  at block <span className="mono">{refusal.node}</span>
                </>
              ) : null}
              : {refusal.message}
            </li>
          ))}
        </ul>
        {refusals.some((refusal) => refusal.code === "names_organisation") ? (
          <span className="muted">{PLACEHOLDER_HINT}</span>
        ) : null}
      </div>
    </div>
  );
}

/** What is set, or that nothing is. */
export function TemplateSummary({
  template,
  organisationName,
}: {
  template: DefaultFlowTemplate | null;
  organisationName: string | null;
}) {
  if (!template) {
    return (
      <p className="muted" style={{ margin: 0 }}>
        No template is set, so a new organisation gets the built-in default flow.
      </p>
    );
  }
  return (
    <dl className="review">
      <dt>Source</dt>
      <dd>
        {organisationName ?? template.source_organisation_id}, flow{" "}
        <span className="mono">{template.source_flow_id}</span>, version {template.source_version}
      </dd>
      <dt>Digest</dt>
      <dd className="mono" title={template.sha256}>
        {shortDigest(template.sha256)}
      </dd>
      <dt>Set</dt>
      <dd>
        by {template.set_by}, {day(template.set_at)}
      </dd>
    </dl>
  );
}

/** The words of the clear confirmation. */
export const CLEAR_MESSAGE =
  "New organisations get the built-in default flow again, and the template is no longer what an organisation's default flow is replaced with. Default flows already made from it are left as they are.";

/** The words of the replace confirmation. */
export function replaceMessage(organisationName: string): string {
  return `${organisationName}'s default flow, the one that answers its catch-all, is replaced with the template as a new published version. It keeps its name and the numbers it claims, and the previous version is kept so it can be made live again. Unpublished edits in its draft are discarded.`;
}

/** The result, in a line. */
export function replacedSentence(replaced: ReplacedDefaultFlow): string {
  return replaced.created
    ? `The organisation had no default flow, so one was made from the template (version ${replaced.published_version})`
    : `Default flow replaced: version ${replaced.published_version} is live${
        replaced.previous_version != null ? `, version ${replaced.previous_version} is kept` : ""
      }`;
}

/** Why the replace button is unavailable, or null when it is not. */
export function whyCannotReplace(template: DefaultFlowTemplate | null | undefined): string | null {
  if (template === undefined) return "Reading the template.";
  if (template === null) return "No default-flow template is set. Choose one under Voice bot first.";
  return null;
}

/** The button and what stands in its way, apart from the page so it can be read without a request. */
export function ReplaceControl({
  template,
  busy,
  onAsk,
}: {
  template: DefaultFlowTemplate | null | undefined;
  busy: boolean;
  onAsk: () => void;
}) {
  const why = whyCannotReplace(template);
  return (
    <>
      {why ? <span className="muted">{why}</span> : null}
      <div className="panel-foot">
        <button className="btn" type="button" disabled={why !== null || busy} onClick={onAsk}>
          Replace default flow with template
        </button>
      </div>
    </>
  );
}

/** On an organisation's page: replace its default flow with the template. */
export function ReplaceDefaultFlowCard({ organisation }: { organisation: OrganisationRecord }) {
  const [template, setTemplate] = useState<DefaultFlowTemplate | null | undefined>(undefined);
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState<ReplacedDefaultFlow | null>(null);
  const [problem, setProblem] = useState<string | null>(null);

  useEffect(() => {
    let current = true;
    api.operator.voiceBot.template
      .get()
      .then((found) => current && setTemplate(found))
      .catch((error) => {
        if (current) setTemplate(null);
        toastError(error);
      });
    return () => {
      current = false;
    };
  }, []);

  const replace = async () => {
    setBusy(true);
    setProblem(null);
    setDone(null);
    try {
      const replaced = await api.operator.organisations.replaceDefaultFlow(organisation.id);
      setDone(replaced);
      toast(replacedSentence(replaced));
    } catch (error) {
      setProblem(
        lacksVoiceBot(error) ? `${(error as ApiError).message}. ${NO_BOT_HINT}` : error instanceof Error ? error.message : "The request failed",
      );
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card panel stack">
      <div className="panel-head">
        <h2>Default flow</h2>
      </div>
      <p className="muted" style={{ margin: 0 }}>
        Replace the flow that answers this organisation's catch-all with the default-flow template. Only on your
        request; nothing else touches a default flow somebody may have edited.
      </p>
      {done ? (
        <div className="notice info" role="status">
          <Icon name="check" />
          <span>{replacedSentence(done)}</span>
        </div>
      ) : null}
      {problem ? (
        <div className="notice warn" role="alert">
          <Icon name="warning" />
          <span>{problem}</span>
        </div>
      ) : null}
      <ReplaceControl template={template} busy={busy} onAsk={() => setConfirming(true)} />
      {confirming ? (
        <Confirm
          title="Replace the default flow?"
          message={replaceMessage(organisation.name)}
          confirm="Replace"
          onConfirm={() => void replace()}
          onClose={() => setConfirming(false)}
        />
      ) : null}
    </div>
  );
}

/** On the voice bot page: choose the template, read it, clear it. */
export function DefaultFlowTemplateCard() {
  const [template, setTemplate] = useState<DefaultFlowTemplate | null | undefined>(undefined);
  const [organisations, setOrganisations] = useState<OrganisationRecord[]>([]);
  const [organisationId, setOrganisationId] = useState("");
  // The flow that takes the chosen organisation's catch-all: undefined while it is read, null when none does.
  const [catchAll, setCatchAll] = useState<ClaimedBy | null | undefined>(undefined);
  const [busy, setBusy] = useState(false);
  const [refusals, setRefusals] = useState<TemplateRefusal[]>([]);
  const [problem, setProblem] = useState<string | null>(null);
  const [clearing, setClearing] = useState(false);

  useEffect(() => {
    void (async () => {
      try {
        setTemplate(await api.operator.voiceBot.template.get());
      } catch (error) {
        setTemplate(null);
        toastError(error);
      }
      try {
        setOrganisations(await api.operator.organisations.list());
      } catch (error) {
        toastError(error);
      }
    })();
  }, []);

  const choose = async (id: string) => {
    setOrganisationId(id);
    setRefusals([]);
    setProblem(null);
    setCatchAll(undefined);
    if (!id) return;
    try {
      const claims = await api.operator.organisations.claimed(id);
      setCatchAll(claims.catch_all);
    } catch (error) {
      setCatchAll(null);
      toastError(error);
    }
  };

  const use = async () => {
    if (!organisationId || !catchAll) return;
    setBusy(true);
    setRefusals([]);
    setProblem(null);
    try {
      setTemplate(await api.operator.voiceBot.template.set(organisationId, catchAll.flow_id));
      toast("The default-flow template is set");
    } catch (error) {
      const reasons = templateRefusals(error);
      if (reasons.length > 0) setRefusals(reasons);
      else if (lacksVoiceBot(error)) setProblem(`${(error as ApiError).message}. ${NO_BOT_HINT}`);
      else toastError(error);
    } finally {
      setBusy(false);
    }
  };

  const clear = async () => {
    try {
      await api.operator.voiceBot.template.clear();
      setTemplate(null);
      toast("The default-flow template is cleared");
    } catch (error) {
      toastError(error);
    }
  };

  const sourceName = template
    ? (organisations.find((candidate) => candidate.id === template.source_organisation_id)?.name ?? null)
    : null;

  return (
    <div className="card panel stack" style={{ maxWidth: 720 }}>
      <div className="panel-head">
        <h2>Default-flow template</h2>
      </div>
      <div className="notice info">
        <Icon name="bot" />
        <span>
          Every default flow can be made from one organisation's live flow instead of the built-in one: a new
          organisation's, the one applied to an existing organisation and the one organisations are brought up to.
          It is a snapshot of the live version, not a link: editing the source later changes nothing.
        </span>
      </div>
      {template === undefined ? (
        <div className="loading">Loading…</div>
      ) : (
        <TemplateSummary template={template} organisationName={sourceName} />
      )}
      <div className="stack">
        <strong>Use a flow as the template</strong>
        <Field label="Organisation">
          <select className="select" value={organisationId} onChange={(event) => void choose(event.target.value)}>
            <option value="">Choose an organisation</option>
            {organisations.map((candidate) => (
              <option key={candidate.id} value={candidate.id}>
                {candidate.name}
              </option>
            ))}
          </select>
        </Field>
        {organisationId && catchAll === null ? (
          <span className="muted">
            No live flow of this organisation takes its catch-all, and only such a flow can be the template.
          </span>
        ) : null}
        {catchAll ? (
          <span>
            Flow: <strong>{catchAll.flow_name}</strong>, the one that takes every other number. Its live version is
            taken.
          </span>
        ) : null}
      </div>
      {refusals.length > 0 ? <RefusalList refusals={refusals} /> : null}
      {problem ? (
        <div className="notice warn" role="alert">
          <Icon name="warning" />
          <span>{problem}</span>
        </div>
      ) : null}
      <div className="panel-foot">
        {template ? (
          <button className="btn danger" type="button" disabled={busy} onClick={() => setClearing(true)}>
            Clear the template
          </button>
        ) : null}
        <button className="btn primary" type="button" disabled={busy || !catchAll} onClick={() => void use()}>
          Use this flow as the template
        </button>
      </div>
      {clearing ? (
        <Confirm
          title="Clear the template?"
          message={CLEAR_MESSAGE}
          confirm="Clear"
          onConfirm={() => void clear()}
          onClose={() => setClearing(false)}
        />
      ) : null}
    </div>
  );
}
