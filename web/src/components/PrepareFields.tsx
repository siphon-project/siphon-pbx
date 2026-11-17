// The two settings of a voice bot somebody else runs that concern the moment before the call is answered:
// where its brief is sent while the caller is still ringing, and where the bot may ask the media connection
// to go. Shared by an organisation's bot form and the operator's, so the wording is one.

import { instanceDomainProblem, prepareUrlProblem } from "../voiceBot";
import { Field } from "./Fields";

export function PrepareFields({
  prepareUrl,
  instanceDomain,
  onPrepareUrl,
  onInstanceDomain,
  prepareClosed,
}: {
  prepareUrl: string;
  instanceDomain: string;
  onPrepareUrl: (value: string) => void;
  onInstanceDomain: (value: string) => void;
  /** Why the prepare URL cannot be changed here, which disables it; undefined when it can. */
  prepareClosed?: string;
}) {
  const prepareProblem = prepareUrlProblem(prepareUrl);
  const domainProblem = instanceDomainProblem(instanceDomain);
  return (
    <>
      <Field
        label="Prepare URL"
        hint={
          prepareProblem ??
          "Optional. The call's brief is sent here, signed with the bot's secret, while the caller is still ringing. https://, or http:// only to this machine or a private network. Leave empty to send nothing."
        }
      >
        <input
          className="input mono"
          placeholder="https://bot.example.com/prepare"
          value={prepareUrl}
          onChange={(event) => onPrepareUrl(event.target.value)}
          disabled={prepareClosed !== undefined}
          title={prepareClosed}
          spellCheck={false}
        />
      </Field>
      <Field
        label="Instance domain"
        hint={
          domainProblem ??
          "Optional. The DNS name under which the bot may ask the media connection to go: this name and every name under it, and nothing else. Leave empty to allow none."
        }
      >
        <input
          className="input mono"
          placeholder="bots.example.com"
          value={instanceDomain}
          onChange={(event) => onInstanceDomain(event.target.value)}
          spellCheck={false}
        />
      </Field>
    </>
  );
}
