// The two settings of a voice bot somebody else runs that concern the moment before the call is answered:
// where its brief is sent while the caller is still ringing, and where the bot may ask the media connection
// to go. Shared by an organisation's bot form and the operator's, so the wording is one.

import { instanceDomainProblem, instanceNetworkProblem, prepareUrlProblem } from "../voiceBot";
import { Field } from "./Fields";

export function PrepareFields({
  prepareUrl,
  instanceDomain,
  instanceNetwork,
  onPrepareUrl,
  onInstanceDomain,
  onInstanceNetwork,
  prepareClosed,
}: {
  prepareUrl: string;
  instanceDomain: string;
  instanceNetwork: string;
  onPrepareUrl: (value: string) => void;
  onInstanceDomain: (value: string) => void;
  onInstanceNetwork: (value: string) => void;
  /** Why the prepare URL cannot be changed here, which disables it; undefined when it can. */
  prepareClosed?: string;
}) {
  const prepareProblem = prepareUrlProblem(prepareUrl);
  const domainProblem = instanceDomainProblem(instanceDomain);
  const networkProblem = instanceNetworkProblem(instanceNetwork);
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
      <Field
        label="Instance network"
        hint={
          networkProblem ??
          "Optional. For a bot behind an internal load balancer that has an address and no name: the networks, one to eight CIDRs separated by commas or new lines, inside which the bot may name an instance by its IP address. Each must lie inside a private network this deployment allows. Leave empty to allow none."
        }
      >
        <textarea
          className="input mono"
          rows={2}
          placeholder="10.0.0.0/24"
          value={instanceNetwork}
          onChange={(event) => onInstanceNetwork(event.target.value)}
          spellCheck={false}
        />
      </Field>
    </>
  );
}
