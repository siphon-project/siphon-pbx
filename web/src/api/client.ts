// The one way the UI talks to siphon-pbx: the same public API an integration uses.

import { appUrl } from "../base";
import type { Flow } from "../flow/model";
import type { Locale } from "../i18n";
import { sectionRefusalMessage } from "../sections";
import type {
  IceServers,
  AccessRule,
  OperatorOrganisationRetention,
  OrganisationRetention,
  RetentionKind,
  RetentionPolicy,
  RetentionPolicyView,
  StorageView,
  TranslationLimits,
  SiprecPolicy,
  SiprecSettings,
  SiprecView,
  WebsocketOrigins,
  TransferPolicy,
  TransferSettings,
  TransferSettingsView,
  AddressRules,
  AgentChange,
  AgentLogin,
  AddressStatus,
  ArnaconConnection,
  ArnaconDeployment,
  ArnaconLine,
  WrittenWildcard,
  AiModel,
  AiModelSettings,
  AiProvider,
  AiProviderKindDescription,
  AiProviderSettings,
  AiVoice,
  AiVoiceSettings,
  Choices,
  CountryPlan,
  NewOrganisation,
  ApiToken,
  AssertionCredentialJSON,
  Ban,
  Binding,
  ClusterDone,
  Clustered,
  OperatorTrunkRegistration,
  ClusterOverview,
  BrandAssetKind,
  Branding,
  BrandSettings,
  CallHold,
  CallRecord,
  LiveCallList,
  CallTranscript,
  CarrierNetworkApproval,
  CarrierNetworks,
  CertificateStatus,
  CopilotAvailability,
  CopilotDraft,
  CopilotRequest,
  CreationOptionsJSON,
  CredentialState,
  DeviceCredential,
  DiallingPlanState,
  Enrolment,
  ExchangeKind,
  ExchangeSummary,
  ExchangeView,
  CallForwarding,
  Extension,
  ExtensionRegistration,
  FeatureCode,
  FeatureCodeSettings,
  FlowDirection,
  FlowRecord,
  FlowSummary,
  FlowVersion,
  GeoRules,
  GeoStatus,
  ImsLine,
  ImsLineRegistrations,
  Invitation,
  InviteDetails,
  IssuedApiToken,
  IssuedOperatorToken,
  IssuedCredential,
  IssuedDeviceCredential,
  NewDeviceCredential,
  IssuedProvisioningLink,
  LiveCall,
  Mailbox,
  MailboxSettings,
  MailTestSent,
  MailTransport,
  LocaleChoice,
  MailTransportSettings,
  NewAccessRule,
  MakeLiveOutcome,
  Me,
  MediaSystem,
  NewApiToken,
  NewExtension,
  NewOperatorToken,
  NumberPlan,
  OperatorInviteDetails,
  OperatorMe,
  OperatorRecord,
  OperatorToken,
  Organisation,
  OrganisationMail,
  OrganisationRecord,
  OrganisationSystem,
  OrganisationUser,
  OutboundFlowState,
  OverrideReset,
  Passkey,
  LogQuery,
  PbxLog,
  PbxSystem,
  People,
  Prompt,
  PublishOutcome,
  QueueAgents,
  QueueRecord,
  QueueSettings,
  Range,
  Reading,
  RecoveryCodes,
  RegistrationCredentialJSON,
  RequestOptionsJSON,
  IdentityProviderSettings,
  IdentityProviderState,
  PermissionGroup,
  PermissionGroupSettings,
  LinkStatus,
  SignInMethods,
  Role,
  Section,
  Schedule,
  ScheduleOutcome,
  ScheduleRecord,
  ScheduleStatus,
  SecondFactorAsked,
  SecondFactorPolicy,
  SecondFactorStatus,
  SecondStep,
  SeriesName,
  SimulateRequest,
  Simulation,
  SipLog,
  SipSystem,
  Status,
  SystemInfo,
  TeamsConnection,
  TeamsDeployment,
  TeamsLine,
  WhatsAppConnection,
  WhatsAppNumber,
  Toggle,
  TranscriberSettings,
  TranscriberSettingsRead,
  TranslatorSettings,
  TranslatorSettingsRead,
  Trunk,
  TrunkHealth,
  TrunkRegistration,
  TrunkSettings,
  OrganisationNumber,
  NumberEntry,
  SpokenLanguageChoice,
  UserInvitation,
  UserInviteDetails,
  Validation,
  ViewLink,
  AnnouncementEndpoint,
  AnnouncementEndpointSettings,
  AnnouncementEndpointTest,
  AnnouncementEndpointWithSecret,
  DeploymentAnnouncementEndpoint,
  DeploymentAnnouncementEndpointSettings,
  DeploymentAnnouncementEndpointWritten,
  ProvidedAnnouncementEndpoint,
  VoiceBot,
  VoiceBotContextDescription,
  VoiceBotMediaDescription,
  AudioSettingDescription,
  VoiceBotSettings,
  CdrDelivery,
  CdrDeliveryQuery,
  CdrDeliveryRead,
  CdrDeliverySettings,
  CdrPage,
  CdrResendFrom,
  DeploymentCdrDelivery,
  DeploymentCdrDeliverySettings,
  DeploymentRecordingDelivery,
  DeploymentRecordingDeliverySettings,
  DeploymentVoiceBot,
  DefaultFlowUpdate,
  DefaultFlowTemplate,
  OrganisationClaims,
  ReplacedDefaultFlow,
  RecordingDeliveryRead,
  RecordingDeliverySettings,
  RecordingDeliveryWritten,
  RecordingUpload,
  RecordingUploadState,
  DeploymentTranslator,
  DeploymentTranslatorSettings,
  DeploymentVoiceBotSettings,
  ProvidedVoiceBot,
  VoiceRuntimeHosting,
} from "./types";

/** An error the API answered with, or a network failure (status 0). */
export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly body: unknown;
  /** How many seconds the answer's `Retry-After` says to wait before trying again, if it said. */
  readonly retryAfterSeconds: number | null;

  constructor(status: number, code: string, message: string, body: unknown, retryAfterSeconds: number | null = null) {
    super(message);
    this.status = status;
    this.code = code;
    this.body = body;
    this.retryAfterSeconds = retryAfterSeconds;
  }
}

/** `Retry-After` in whole seconds, as siphon-pbx sends it; null when it is missing or a date. */
function retryAfterSeconds(response: Response): number | null {
  const value = response.headers.get("Retry-After")?.trim();
  return value && /^[0-9]+$/.test(value) ? Number(value) : null;
}

/** Whoever wants to know when a session ends (the app shows the sign-in page). */
let onUnauthorized: (() => void) | null = null;
export function whenUnauthorized(handler: () => void): void {
  onUnauthorized = handler;
}

/** Whoever wants to know that the session may only enrol a second factor now (a requirement came in while it was
 *  open): the app shows the enrolment screen. */
let onEnrolmentRequired: (() => void) | null = null;
export function whenEnrolmentRequired(handler: () => void): void {
  onEnrolmentRequired = handler;
}

interface RequestOptions {
  body?: unknown;
  raw?: Blob;
  contentType?: string;
  /** Status codes that carry a normal answer rather than an error (a refused publish). */
  accept?: number[];
}

async function request<T>(method: string, path: string, options: RequestOptions = {}): Promise<T> {
  const headers: Record<string, string> = {};
  if (method !== "GET") headers["X-Requested-With"] = "siphon-pbx";
  let body: BodyInit | undefined;
  if (options.raw) {
    body = options.raw;
    headers["Content-Type"] = options.contentType ?? "application/octet-stream";
  } else if (options.body !== undefined) {
    body = JSON.stringify(options.body);
    headers["Content-Type"] = "application/json";
  }
  let response: Response;
  try {
    response = await fetch(appUrl(`/api/v1${path}`), { method, headers, body, credentials: "same-origin" });
  } catch (error) {
    throw new ApiError(0, "network", "The PBX cannot be reached", error);
  }
  const text = await response.text();
  let parsed: unknown = null;
  if (text) {
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = text;
    }
  }
  if (response.ok || options.accept?.includes(response.status)) {
    return parsed as T;
  }
  const detail = (parsed as { error?: { code?: string; message?: string } } | null)?.error;
  // Signing in and asking whether anyone is signed in answer 401 as a normal outcome.
  if (response.status === 401 && path !== "/session" && path !== "/operator/session") onUnauthorized?.();
  const code = detail?.code ?? "http";
  if (response.status === 403 && code === "second_factor_enrolment_required") onEnrolmentRequired?.();
  const message = detail?.message ?? `the request failed (${response.status})`;
  throw new ApiError(
    response.status,
    code,
    // A member whose groups do not grant a section is told which to ask for, not left with a generic refusal.
    sectionRefusalMessage(code, message) ?? message,
    parsed,
    retryAfterSeconds(response),
  );
}

const get = <T>(path: string) => request<T>("GET", path);
const post = <T>(path: string, body?: unknown) => request<T>("POST", path, { body });
const put = <T>(path: string, body?: unknown) => request<T>("PUT", path, { body });
const remove = (path: string) => request<null>("DELETE", path);
const segment = encodeURIComponent;

/** The query string of a log read. `after` is sent even when empty: that is "follow from nothing", which is
 *  not the same as no cursor at all. */
function logQueryString(query: LogQuery): string {
  const parts: string[] = [];
  if (query.level) parts.push(`level=${segment(query.level)}`);
  if (query.node) parts.push(`node=${segment(query.node)}`);
  if (query.before) parts.push(`before=${segment(query.before)}`);
  if (query.after !== undefined) parts.push(`after=${segment(query.after)}`);
  return parts.length > 0 ? `?${parts.join("&")}` : "";
}

/** The query string of a delivery list: only what is given. */
export function cdrDeliveryQuery(query: CdrDeliveryQuery): string {
  const parts = new URLSearchParams();
  if (query.state) parts.set("state", query.state);
  if (query.limit !== undefined) parts.set("limit", String(query.limit));
  if (query.before !== undefined) parts.set("before", String(query.before));
  if (query.organisation) parts.set("organisation", query.organisation);
  const text = parts.toString();
  return text === "" ? "" : `?${text}`;
}

/** Two-step sign-in for the account the session under `prefix` is signed in as. A wrong code or password
 *  is a 403, so the page stays signed in. */
function secondFactor(prefix: "/session" | "/operator/session") {
  return {
    status: () => get<SecondFactorStatus>(`${prefix}/second-factor`),
    /** A new secret for the app, shown this once. */
    enrol: () => post<Enrolment>(`${prefix}/second-factor/enrolment`),
    /** Turns it on with a code from the app and ends the account's other sessions. */
    confirm: (code: string) => post<RecoveryCodes>(`${prefix}/second-factor/enrolment/confirm`, { code }),
    disable: (password: string) => request<null>("DELETE", `${prefix}/second-factor`, { body: { password } }),
    /** New recovery codes; the old ones stop working. */
    regenerate: (password: string) => post<RecoveryCodes>(`${prefix}/second-factor/recovery-codes`, { password }),
  };
}

/** Two-step sign-in of an organisation's user or of an operator: the same calls under another path. */
export type SecondFactorApi = ReturnType<typeof secondFactor>;

/** Passkeys of the account the session under `prefix` is signed in as. A refused passkey or a wrong password
 *  is a 403, so the page stays signed in. */
function passkeys(prefix: "/session" | "/operator/session") {
  return {
    list: () => get<Passkey[]>(`${prefix}/passkeys`),
    /** Options for the browser to make a new passkey with, for five minutes. The password is checked first, so
     *  a wrong one is refused before the browser makes a passkey. */
    registrationOptions: (password: string) => post<CreationOptionsJSON>(`${prefix}/passkeys/registration`, { password }),
    /** Stores the passkey the browser made; the password is checked again. */
    add: (name: string, password: string, credential: RegistrationCredentialJSON) =>
      post<Passkey>(`${prefix}/passkeys`, { name, password, credential }),
    rename: (id: string, name: string) => put<Passkey>(`${prefix}/passkeys/${segment(id)}`, { name }),
    remove: (id: string, password: string) =>
      request<null>("DELETE", `${prefix}/passkeys/${segment(id)}`, { body: { password } }),
  };
}

/** Passkeys of an organisation's user or of an operator: the same calls under another path. */
export type PasskeysApi = ReturnType<typeof passkeys>;

/** Setting an organisation up with its invite; the administrator's address is the invite's. */
export interface SetupRequest {
  invite: string;
  setup: {
    organisation: Organisation;
    administrator: { name: string; password: string };
    extensions: { first: string; count: number; names: string[] } | null;
  };
}

export const api = {
  status: () => get<Status>("/status"),
  /** The deployment's mark, for an `<img>`; `revision` from the status makes a changed mark load anew. */
  brandMarkUrl: (revision: number) => appUrl(`/api/v1/brand/mark?r=${revision}`),
  /** The token travels in a body, not the URL, so it stays out of access logs. */
  invite: (invite: string) => post<InviteDetails>("/setup/invite", { invite }),
  setup: (body: SetupRequest) => post<Me>("/setup", body),
  me: () => get<Me>("/session"),
  /** The TURN relays a browser phone may use, each under a credential minted for the signed-in user: an
   *  empty list where the deployment runs no relay. A credential is short-lived, so ask again per call. */
  iceServers: () => get<IceServers>("/webrtc/ice-servers"),
  /** Who signed in, or for an account with two-step sign-in on, the pending sign-in `completeSignIn` finishes. */
  signIn: (email: string, password: string) => post<Me | SecondFactorAsked>("/session", { email, password }),
  /** A wrong code is a 403; one with the code `sign_in_again` means the password has to be given again. */
  completeSignIn: (pending: string, step: SecondStep) => post<Me>("/session/second-factor", { pending, ...step }),
  /** Options for signing in with a passkey; needs no session. */
  passkeySignInOptions: () => post<RequestOptionsJSON>("/session/passkey/options"),
  /** A refused passkey is a 403; one with the code `passkey_expired` means the options have to be asked again. */
  signInWithPasskey: (credential: AssertionCredentialJSON) => post<Me>("/session/passkey", credential),
  /** Sign out, or leave an organisation entered from the operator console: whichever session this is. */
  signOut: () => remove("/session"),
  /** Open a one-time link from the operator console: the token travels in a body, as an invite does. */
  enterView: (token: string) => post<Me>("/view", { token }),
  /** What an invite to join the organisation says; needs no session, and the token travels in a body. */
  joinInvite: (invite: string) => post<UserInviteDetails>("/join/invite", { invite }),
  /** Accept an invite to join the organisation and be signed in as the new user. */
  join: (invite: string, name: string, password: string) => post<Me>("/join", { invite, name, password }),
  /** The organisation's people: an administrator's. Taking the last administrator away is a 409. */
  users: {
    list: () => get<People>("/users"),
    /** The link opens the join page on the organisation's hostname and is shown this once. */
    invite: (email: string, role: Role) => post<UserInvitation>("/users/invites", { email, role }),
    withdrawInvite: (id: string) => remove(`/users/invites/${segment(id)}`),
    setRole: (id: string, role: Role) => put<OrganisationUser>(`/users/${segment(id)}/role`, { role }),
    remove: (id: string) => remove(`/users/${segment(id)}`),
    /** An administrator changes anybody's display name. */
    rename: (id: string, name: string) => put<OrganisationUser>(`/users/${segment(id)}/name`, { name }),
    /** An administrator sets the language somebody speaks on a call, or clears it with null. */
    setSpokenLanguage: (id: string, spokenLanguage: string | null) =>
      put<OrganisationUser>(`/users/${segment(id)}/spoken-language`, { spoken_language: spokenLanguage }),
    /** An administrator unlinks somebody from the identity provider; 409 when that leaves them no way in. */
    unlinkIdentityProvider: (id: string) => remove(`/users/${segment(id)}/identity-provider`),
  },
  /** Change the signed-in user's own display name. */
  rename: (name: string) => put<OrganisationUser>("/session/name", { name }),
  /** Set the language the signed-in user speaks on a call (not the one the app speaks to them), or clear it. */
  setSpokenLanguage: (spokenLanguage: string | null) =>
    put<OrganisationUser>("/session/spoken-language", { spoken_language: spokenLanguage } satisfies SpokenLanguageChoice),
  /** The signed-in user's link to the organisation's identity provider. Starting one is a navigation to
   *  \`/api/v1/session/identity-provider/link/start\`; the provider's answer comes back to \`/you?link=<state>\`,
   *  which \`completeLink\` finishes from this session. */
  identityLink: {
    status: () => get<LinkStatus>("/session/identity-provider"),
    complete: (state: string) => post<LinkStatus>("/session/identity-provider/link", { state }),
    unlink: () => remove("/session/identity-provider"),
  },
  secondFactor: secondFactor("/session"),
  passkeys: passkeys("/session"),
  /** Which ways in this hostname offers. Needs no session. Where the provider is offered, the sign-in page
   *  links to \`/api/v1/session/oidc/start?return=/path\`, a navigation rather than a call; a refusal comes
   *  back to the page as \`?oidc_error=<code>\`. */
  signInMethods: () => get<SignInMethods>("/session/methods"),
  /** Ends every other session of the account; this one goes on. A wrong current password is a 403. */
  changePassword: (currentPassword: string, newPassword: string) =>
    put<null>("/session/password", { current_password: currentPassword, new_password: newPassword }),
  /** Choose the language the signed-in user sees, or null to clear the choice. */
  setLocale: (locale: Locale | null) => put<LocaleChoice>("/session/locale", { locale }),
  /** The organisation's own access rules. An administrator's; a change that would refuse the address it is
   *  made from is a 409 `access_would_refuse_you`. */
  access: {
    list: () => get<AccessRule[]>("/settings/access"),
    add: (rule: NewAccessRule) => post<AccessRule>("/settings/access", rule),
    remove: (id: string) => remove(`/settings/access/${segment(id)}`),
  },
  /** Where the organisation's voice bot may hand a caller on. A write replaces the whole list; it is a 422 for a
   *  target the organisation does not have, a 409 `any_number_not_allowed` while the operator forbids any
   *  number, and a 409 for leaving out a destination a flow still names. */
  transferDestinations: {
    get: () => get<TransferSettingsView>("/settings/transfer-destinations"),
    set: (settings: TransferSettings) => put<TransferSettingsView>("/settings/transfer-destinations", settings),
  },
  /** Whether the organisation takes SIPREC recording sessions, and from which networks. A write is a 409 while
   *  the operator does not let organisations manage their own, and a 422 for a network that is not one. */
  siprec: {
    get: () => get<SiprecView>("/siprec"),
    set: (settings: SiprecSettings) => put<SiprecView>("/siprec", settings),
  },
  /** How long data is kept: what the operator bounded, this organisation's own values and what each kind is
   *  kept for now. A write is a 409 while the operator does not let organisations change the kind, and a 422
   *  outside the operator's range. */
  retention: {
    get: () => get<OrganisationRetention>("/retention"),
    set: (kind: RetentionKind, days: number) => put<OrganisationRetention>(`/retention/${segment(kind)}`, { days }),
    clear: (kind: RetentionKind) => remove(`/retention/${segment(kind)}`),
  },
  organisation: {
    get: () => get<Organisation>("/organisation"),
    update: (organisation: Organisation) => put<Organisation>("/organisation", organisation),
    diallingPlan: () => get<DiallingPlanState>("/organisation/dialling-plan"),
    /** The built-in plan of each common country, to start the organisation's own from. */
    diallingPlans: () => get<CountryPlan[]>("/organisation/dialling-plans"),
    /** An administrator's, or a member's whose group grants `settings`: any other member is refused (`section_required`). */
    setDefaultLocale: (locale: Locale | null) => put<LocaleChoice>("/organisation/default-locale", { locale }),
    /** Whether the organisation's people need a second factor, and the grace they have to set one up. An
     *  administrator's. Turning it on needs the administrator to have a factor first (409 `enrol_first`), and it
     *  cannot be turned off while the deployment requires it (409 `second_factor_required`). */
    secondFactorPolicy: () => get<SecondFactorPolicy>("/organisation/second-factor-policy"),
    setSecondFactorRequired: (required: boolean) =>
      put<SecondFactorPolicy>("/organisation/second-factor-policy", { required }),
    outboundFlow: () => get<OutboundFlowState>("/organisation/outbound-flow"),
    setOutboundFlow: (flow_id: string | null) =>
      put<OutboundFlowState>("/organisation/outbound-flow", { flow_id }),
    /** Set or replace the plan. There is no removing one: the server refuses a null. */
    setDiallingPlan: (plan: NumberPlan) =>
      put<DiallingPlanState>("/organisation/dialling-plan", { plan }),
  },
  /** The websites allowed to open the organisation's browser SIP connection. A write replaces the whole list and
   *  is a 422 for an entry that is not an origin the list takes, a list over 32 or one naming an origin twice. */
  websocketOrigins: {
    get: () => get<WebsocketOrigins>("/organisation/websocket-origins"),
    set: (written: WebsocketOrigins) => put<WebsocketOrigins>("/organisation/websocket-origins", written),
  },
  system: () => get<OrganisationSystem>("/system"),

  /** The operator address only. */
  operator: {
    /** The System view: the live state of each component of the stack, the logs each one genuinely has,
     *  and the three actions an operator may take.
     *
     *  Every read answers a `Reading`, so a component nobody configured, one that did not answer and a real
     *  value are three different answers rather than one shape with zeros in it. The three actions are the
     *  only ones: siphon-sip's admin API can also drain the node, reload its script and mark a carrier
     *  down, and none of those is reachable from here. */
    system: {
      /** This build, the running instances and the state of live calls. The oldest of these endpoints,
       *  kept because it is public API; the panels below supersede what it says. */
      overview: () => get<SystemInfo>("/operator/system"),
      sip: () => get<SipSystem>("/operator/system/sip"),
      /** One page of siphon-sip's retained log from every node, merged by time. The `level` is passed on to
       *  each siphon-sip, so a page is each node's newest records that match rather than the newest of
       *  everything. Not scrollback: bounded rings, emptied by a restart. */
      sipLog: (query: LogQuery = {}) => get<SipLog>(`/operator/system/sip/log${logQueryString(query)}`),
      media: () => get<MediaSystem>("/operator/system/media"),
      pbx: () => get<PbxSystem>("/operator/system/pbx"),
      /** Every node of the cluster: release, schema, siphon-sip and siphon-rtp state, uptime, heartbeat,
       *  leader, trunks owned and calls, with the nodes that are down or did not answer named. */
      cluster: () => get<Reading<ClusterOverview>>("/operator/system/cluster"),
      /** siphon-pbx's own ring from every node, merged by time. */
      pbxLog: (query: LogQuery = {}) => get<PbxLog>(`/operator/system/pbx/log${logQueryString(query)}`),
      /** The phones' bindings on every node's siphon-sip, each row naming its node. */
      registrations: () => get<Clustered<Binding>>("/operator/system/registrations"),
      /** Every trunk's outbound registration at every live node, for every organisation. Read from the
       *  database, so it needs no node to answer. */
      trunkRegistrations: () =>
        get<Reading<OperatorTrunkRegistration[]>>("/operator/system/trunk-registrations"),
      /** Remove every contact of one address of record on the node that holds it (`node`, as the list
       *  labelled it). Hand it the string the list printed: it is siphon-sip's own normalised key, and
       *  nothing is sent to the phone — it finds out at its next REGISTER. It travels in a body, not the
       *  path, so no hop has to agree about `%2F`. */
      dropRegistration: (aor: string, node: string) =>
        request<ClusterDone>("DELETE", "/operator/system/registrations", { body: { aor, node } }),
      bans: () => get<Clustered<Ban>>("/operator/system/bans"),
      /** Lift one ban, by the address the list printed, on every node. The answer says per node whether it
       *  took. */
      unban: (address: string) =>
        request<ClusterDone>("DELETE", `/operator/system/bans/${segment(address)}`),
      calls: () => get<Clustered<LiveCall>>("/operator/system/calls"),
      /** End one live call, by its SIP Call-ID, on the node that carries it (`node`, as the list labelled
       *  it). siphon-sip chooses BYE, CANCEL or 603 from the call's own state, so this is a real teardown
       *  and not a status change. */
      hangUp: (callId: string, node: string) =>
        post<ClusterDone>("/operator/system/calls/hangup", { call_id: callId, node }),
      /** One series over the last `hours`, for a graph. The name is one of a fixed list. */
      series: (name: SeriesName, hours: number) =>
        get<Reading<Range>>(`/operator/system/series/${segment(name)}?hours=${hours}`),
    },
    /** Every captured exchange, traffic no organisation was attributed included; `captures`' shape. */
    captures: {
      list: (hours: number, limit: number, kind: ExchangeKind | null) =>
        get<ExchangeSummary[]>(`/operator/captures?hours=${hours}&limit=${limit}${kind ? `&kind=${kind}` : ""}`),
      exchange: (id: string) => get<ExchangeView>(`/operator/captures/exchange?id=${segment(id)}`),
      pcapUrl: (id: string) => appUrl(`/api/v1/operator/captures/exchange.pcap?id=${segment(id)}`),
    },
    setup: (code: string, operator: { name: string; email: string; password: string }) =>
      post<OperatorMe>("/operator/setup", { code, operator }),
    me: () => get<OperatorMe>("/operator/session"),
    signIn: (email: string, password: string) => post<OperatorMe | SecondFactorAsked>("/operator/session", { email, password }),
    completeSignIn: (pending: string, step: SecondStep) =>
      post<OperatorMe>("/operator/session/second-factor", { pending, ...step }),
    passkeySignInOptions: () => post<RequestOptionsJSON>("/operator/session/passkey/options"),
    signInWithPasskey: (credential: AssertionCredentialJSON) => post<OperatorMe>("/operator/session/passkey", credential),
    signOut: () => remove("/operator/session"),
    secondFactor: secondFactor("/operator/session"),
    passkeys: passkeys("/operator/session"),
    changePassword: (currentPassword: string, newPassword: string) =>
      put<null>("/operator/session/password", { current_password: currentPassword, new_password: newPassword }),
    /** Choose the language the signed-in operator sees, or null to clear the choice. */
    setLocale: (locale: Locale | null) => put<LocaleChoice>("/operator/session/locale", { locale }),
    /** The deployment's own security settings. */
    security: {
      /** The country and network rules, and the databases they place addresses by. A rule whose database is
       *  not loaded is a 409 `geo_database_missing`; rules that would refuse the address they are saved from
       *  are a 409 `access_would_refuse_you`. */
      geo: () => get<GeoStatus>("/operator/security/geo"),
      setGeo: (rules: GeoRules) => put<GeoStatus>("/operator/security/geo", rules),
      clearGeo: () => remove("/operator/security/geo"),
      /** The address rules the TLS proxy enforces. Saving loads them into the proxy at once: rules the proxy
       *  refuses are a 502 `proxy_refused` and a proxy that cannot be reached a 503 `proxy_unreachable`, and
       *  neither keeps anything; rules that would refuse the address they are saved from are a 409
       *  `access_would_refuse_you`, and a server without a proxy answers 409 `proxy_not_configured`. The rate
       *  limit is part of the same write: one without `rate_limit` removes it, and one below the floor is a 422. */
      addresses: () => get<AddressStatus>("/operator/security/addresses"),
      setAddresses: (rules: AddressRules) => put<AddressStatus>("/operator/security/addresses", rules),
      clearAddresses: () => remove("/operator/security/addresses"),
      /** Load the stored rules into the proxy again, after it restarted or lost its file. */
      reloadProxy: () => post<AddressStatus>("/operator/security/addresses/apply", {}),
      /** The wildcard certificate, never with its credentials. Saving loads it into the proxy at once, with the
       *  same 502 `proxy_refused` / 503 `proxy_unreachable` / 409 `proxy_not_configured` as the address rules;
       *  a base or credential that is not one is a 422 that never repeats a credential. */
      certificate: () => get<CertificateStatus>("/operator/security/certificate"),
      setCertificate: (written: WrittenWildcard) => put<CertificateStatus>("/operator/security/certificate", written),
      clearCertificate: () => remove("/operator/security/certificate"),
      /** The wide trunk networks exempt from the SIP abuse controls, and those waiting for an approval. An
       *  approval takes effect at the next `docker compose up -d`; approving one twice is a 409. */
      carrierNetworks: () => get<CarrierNetworks>("/operator/security/carrier-networks"),
      approveCarrierNetwork: (network: string) =>
        post<CarrierNetworkApproval>("/operator/security/carrier-networks", { network }),
      withdrawCarrierNetwork: (network: string) =>
        remove(`/operator/security/carrier-networks?network=${encodeURIComponent(network)}`),
    },
    /** The built-in plan of each common country, which a new organisation's plan starts from. */
    diallingPlans: () => get<CountryPlan[]>("/operator/dialling-plans"),
    organisations: {
      list: () => get<OrganisationRecord[]>("/operator/organisations"),
      get: (id: string) => get<OrganisationRecord>(`/operator/organisations/${segment(id)}`),
      create: (organisation: NewOrganisation) => post<OrganisationRecord>("/operator/organisations", organisation),
      update: (id: string, organisation: Organisation) =>
        put<OrganisationRecord>(`/operator/organisations/${segment(id)}`, organisation),
      /** Refuse its calls, sign-ins and tokens, keeping its data. Disabling a disabled one changes nothing. */
      disable: (id: string) => post<OrganisationRecord>(`/operator/organisations/${segment(id)}/disable`, {}),
      enable: (id: string) => post<OrganisationRecord>(`/operator/organisations/${segment(id)}/enable`, {}),
      /** Delete a disabled organisation and all of its data; a 409 says what is in the way. */
      delete: (id: string) => remove(`/operator/organisations/${segment(id)}`),
      /** The organisation's own access rules, read-only here: adding one is the organisation's. */
      accessRules: (id: string) => get<AccessRule[]>(`/operator/organisations/${segment(id)}/access`),
      /** Remove every one of its access rules, which opens it to every address again. */
      clearAccessRules: (id: string) => remove(`/operator/organisations/${segment(id)}/access`),
      /** Which ways in it allows, as its own sign-in page reads them. */
      signInMethods: (id: string) => get<SignInMethods>(`/operator/organisations/${segment(id)}/sign-in-methods`),
      /** The way back for one that allows its identity provider only while the provider is down: allow every way
       *  in again. Changes that setting and nothing else; changed is false when there was nothing to undo. */
      allowEveryWayIn: (id: string) =>
        post<{ changed: boolean }>(`/operator/organisations/${segment(id)}/sign-in-methods/reset`, {}),
      /** Its transfer destinations, read and set as the organisation's administrator would, recorded in its own
       *  audit log as the operator. */
      transferDestinations: (id: string) =>
        get<TransferSettingsView>(`/operator/organisations/${segment(id)}/transfer-destinations`),
      setTransferDestinations: (id: string, settings: TransferSettings) =>
        put<TransferSettingsView>(`/operator/organisations/${segment(id)}/transfer-destinations`, settings),
      /** Its SIPREC settings, which the operator can always set, recorded in its own audit log as the operator. */
      siprec: (id: string) => get<SiprecView>(`/operator/organisations/${segment(id)}/siprec`),
      setSiprec: (id: string, settings: SiprecSettings) =>
        put<SiprecView>(`/operator/organisations/${segment(id)}/siprec`, settings),
      /** Its allowed web origins, recorded in its own audit log as the operator. */
      websocketOrigins: (id: string) =>
        get<WebsocketOrigins>(`/operator/organisations/${segment(id)}/websocket-origins`),
      setWebsocketOrigins: (id: string, written: WebsocketOrigins) =>
        put<WebsocketOrigins>(`/operator/organisations/${segment(id)}/websocket-origins`, written),
      /** Its value for a kind, which the operator can always set, within the range. */
      setRetention: (id: string, kind: RetentionKind, days: number) =>
        put<OrganisationRetention>(`/operator/organisations/${segment(id)}/retention/${segment(kind)}`, { days }),
      clearRetention: (id: string, kind: RetentionKind) =>
        remove(`/operator/organisations/${segment(id)}/retention/${segment(kind)}`),
      /** Legal hold: nothing of the organisation is deleted by age while it is held. At the console only. */
      hold: (id: string) => put<{ held: boolean }>(`/operator/organisations/${segment(id)}/legal-hold`),
      release: (id: string) => remove(`/operator/organisations/${segment(id)}/legal-hold`),
      addHostname: (id: string, hostname: string) =>
        post<OrganisationRecord>(`/operator/organisations/${segment(id)}/hostnames`, { hostname }),
      removeHostname: (id: string, hostname: string) =>
        remove(`/operator/organisations/${segment(id)}/hostnames/${segment(hostname)}`),
      setSipDomain: (id: string, sipDomain: string | null) =>
        put<OrganisationRecord>(`/operator/organisations/${segment(id)}/sip-domain`, { sip_domain: sipDomain }),
      /** Give the organisation the operator's own identifier, once: unique across the deployment, and a 409
       *  for any change to one already set, clearing it included. */
      setExternalRef: (id: string, externalRef: string) =>
        put<OrganisationRecord>(`/operator/organisations/${segment(id)}/external-ref`, { external_ref: externalRef }),
      /** Its dialling plan, in the shape its own settings route answers: null for an organisation created
       *  before one was required. */
      diallingPlan: (id: string) => get<DiallingPlanState>(`/operator/organisations/${segment(id)}/dialling-plan`),
      /** Set or replace it; refused (422) as the organisation's own route refuses, a null plan included. */
      setDiallingPlan: (id: string, plan: NumberPlan) =>
        put<DiallingPlanState>(`/operator/organisations/${segment(id)}/dialling-plan`, { plan }),
      /** The IMS home domain, which several organisations may share; null takes it away. */
      setImsDomain: (id: string, imsDomain: string | null) =>
        put<OrganisationRecord>(`/operator/organisations/${segment(id)}/ims-domain`, { ims_domain: imsDomain }),
      /** Which extensions are reached through an IMS core, and at which public identity. */
      imsLines: (id: string) => get<ImsLine[]>(`/operator/organisations/${segment(id)}/ims-lines`),
      /** Which devices of each IMS line are registered to the IMS. Read-only. */
      imsRegistrations: (id: string) =>
        get<ImsLineRegistrations[]>(`/operator/organisations/${segment(id)}/ims-registrations`),
      bindImsLine: (id: string, extension: string, impu: string, deskImpi: string | null) =>
        put<ImsLine>(`/operator/organisations/${segment(id)}/ims-lines/${segment(extension)}`, {
          impu,
          desk_impi: deskImpi,
        }),
      /** The internet P-CSCF IMS desk phones register through; null takes it away. */
      setImsPcscf: (id: string, pcscf: string | null) =>
        put<OrganisationRecord>(`/operator/organisations/${segment(id)}/ims-pcscf`, { ims_pcscf: pcscf }),
      /** The conference factory URI an originating call is continued to the core unchanged at; null takes it away. */
      setConferenceFactoryUri: (id: string, uri: string | null) =>
        put<OrganisationRecord>(`/operator/organisations/${segment(id)}/conference-factory-uri`, {
          conference_factory_uri: uri,
        }),
      unbindImsLine: (id: string, extension: string) =>
        remove(`/operator/organisations/${segment(id)}/ims-lines/${segment(extension)}`),
      invite: (id: string, email: string) => post<Invitation>(`/operator/organisations/${segment(id)}/invite`, { email }),
      /** What its live flows claim, which names the flow that takes its catch-all. */
      claimed: (id: string) => get<OrganisationClaims>(`/operator/organisations/${segment(id)}/numbers`),
      /** Give the flow holding its catch-all the template as a new published version (200), or make that flow
       *  when it has none (201). 409 `conflict` while no template is set, 409 `no_deployment_voice_bot`. */
      replaceDefaultFlow: (id: string) =>
        post<ReplacedDefaultFlow>(`/operator/organisations/${segment(id)}/default-flow/replace`, { confirm: true }),
      /** A one-time link into the organisation, to open on its own hostname and act as it there. */
      view: (id: string) => post<ViewLink>(`/operator/organisations/${segment(id)}/view`),
      /** Its Microsoft Teams subdomain: it is `<label>.<base>` to Teams. Refused (409 `teams_not_enabled`)
       *  on a deployment that is no Teams SBC, and (409) when another organisation holds the label. */
      setTeamsLabel: (id: string, label: string) =>
        put<OrganisationRecord>(`/operator/organisations/${segment(id)}/teams-label`, { teams_label: label }),
      clearTeamsLabel: (id: string) =>
        request<OrganisationRecord>("DELETE", `/operator/organisations/${segment(id)}/teams-label`),
    },
    /** The operator's API tokens, which a program presents to act as the operator who issued them. Only a
     *  session lists, issues and revokes them; a token never does. */
    tokens: {
      list: () => get<OperatorToken[]>("/operator/tokens"),
      issue: (token: NewOperatorToken) => post<IssuedOperatorToken>("/operator/tokens", token),
      revoke: (id: string) => remove(`/operator/tokens/${segment(id)}`),
    },
    /** The deployment as a Microsoft Teams Direct Routing SBC. */
    teams: () => get<TeamsDeployment>("/operator/teams"),
    /** The deployment as an Arnacon app endpoint: whether it is one, and its app domain. */
    arnacon: () => get<ArnaconDeployment>("/operator/arnacon"),
    /** The operators of this siphon-pbx. Nobody removes themselves; that is a 409. */
    operators: {
      list: () => get<OperatorRecord[]>("/operator/operators"),
      /** The link opens the join page at the operator address and is shown this once. */
      invite: (email: string) => post<Invitation>("/operator/operators/invite", { email }),
      remove: (id: string) => remove(`/operator/operators/${segment(id)}`),
    },
    /** The instance's default mail server. Its password goes in and never comes back out. */
    mail: {
      get: () => get<MailTransport | null>("/operator/mail"),
      set: (settings: MailTransportSettings) => put<MailTransport>("/operator/mail", settings),
      remove: () => remove("/operator/mail"),
      /** Sends a fixed test message; a server that refuses comes back as a 502 carrying its own words. */
      test: (to: string) => post<MailTestSent>("/operator/mail/test", { to }),
    },
    /** Whether organisations may let their voice bot send a caller to any number: one setting for all of them. */
    transferPolicy: {
      get: () => get<TransferPolicy>("/operator/transfer-policy"),
      set: (policy: TransferPolicy) => put<TransferPolicy>("/operator/transfer-policy", policy),
    },
    /** How long each kind of data is kept: the whole policy, and every organisation's values. */
    retention: {
      get: () => get<RetentionPolicyView>("/operator/retention"),
      set: (policy: RetentionPolicy) => put<RetentionPolicyView>("/operator/retention", policy),
      organisations: () => get<OperatorOrganisationRetention[]>("/operator/retention/organisations"),
    },
    /** What each organisation stores, from the leader's last measurement. */
    storage: {
      /** `month` is `YYYY-MM`, the month translated time is summed over; this month when left out. */
      get: (month?: string) => get<StorageView>(month ? `/operator/storage?month=${segment(month)}` : "/operator/storage"),
    },
    /** How many calls may be translated at once, for the deployment and for each organisation, with what is in
     *  use. `null` clears a cap (unlimited); every change answers the caps as they now stand. */
    translationLimits: {
      get: () => get<TranslationLimits>("/operator/translation-limits"),
      setDeployment: (concurrent: number | null) =>
        put<TranslationLimits>("/operator/translation-limits", { concurrent }),
      setOrganisation: (id: string, concurrent: number | null) =>
        put<TranslationLimits>(`/operator/organisations/${segment(id)}/translation-limit`, { concurrent }),
    },
    /** Whether organisations may manage their own SIPREC settings: one setting for all of them. */
    siprecPolicy: {
      get: () => get<SiprecPolicy>("/operator/siprec"),
      set: (policy: SiprecPolicy) => put<SiprecPolicy>("/operator/siprec", policy),
    },
    /** The translator the deployment provides for every organisation. Its secret goes in and never comes back
     *  out; the first save needs one. Removing it is a 409 while organisations may not add their own. */
    translator: {
      get: () => get<DeploymentTranslator | null>("/operator/translator"),
      set: (settings: DeploymentTranslatorSettings) => put<DeploymentTranslator>("/operator/translator", settings),
      remove: () => remove("/operator/translator"),
    },
    /** The voice bot the deployment provides for every organisation. Its secret goes in and never comes
     *  back out; the first save needs one. */
    voiceBot: {
      get: () => get<DeploymentVoiceBot | null>("/operator/voice-bot"),
      /** What each `context` setting sends, in the server's words, for the picker. */
      contexts: () => get<VoiceBotContextDescription[]>("/operator/voice-bot-contexts"),
      media: () => get<VoiceBotMediaDescription[]>("/operator/voice-bot-media"),
      audio: () => get<AudioSettingDescription[]>("/operator/voice-bot-audio"),
      set: (settings: DeploymentVoiceBotSettings) => put<DeploymentVoiceBot>("/operator/voice-bot", settings),
      remove: () => remove("/operator/voice-bot"),
      /** Where the recording notice is played from: a WAV the console puts in an audio element. */
      get noticeUrl() {
        return appUrl("/api/v1/operator/voice-bot/notice");
      },
      /** Upload the recording notice, or replace it, held to the rules of a prompt. Answers with the bot. */
      setNotice: (file: Blob) =>
        request<DeploymentVoiceBot>("PUT", "/operator/voice-bot/notice", { raw: file, contentType: "audio/wav" }),
      /** Remove it. Refused (409) while new organisations are set to be recorded. Answers with the bot. */
      removeNotice: () => request<DeploymentVoiceBot>("DELETE", "/operator/voice-bot/notice"),
      /** Bring the organisations whose default flow is still exactly what was provisioned up to the current
       *  default, as a new published version each, or with `dryRun` list what would change and write nothing.
       *  Never run by anything but this request. */
      updateDefaultFlows: (dryRun: boolean) =>
        post<DefaultFlowUpdate>("/operator/voice-bot/default-flow", { dry_run: dryRun }),
      /** The flow default flows are made from. Read as null while none is set (the server answers 404). */
      template: {
        get: async (): Promise<DefaultFlowTemplate | null> => {
          try {
            return await get<DefaultFlowTemplate>("/operator/voice-bot/default-flow-template");
          } catch (error) {
            if (error instanceof ApiError && error.status === 404) return null;
            throw error;
          }
        },
        /** A 422 `template_refused` carries every reason in `error.reasons`; 409 `no_deployment_voice_bot`
         *  while there is no bot. */
        set: (organisationId: string, flowId: string) =>
          put<DefaultFlowTemplate>("/operator/voice-bot/default-flow-template", {
            organisation_id: organisationId,
            flow_id: flowId,
          }),
        clear: () => remove("/operator/voice-bot/default-flow-template"),
      },
    },
    /** The announcement endpoint the deployment provides for every organisation. Its signing secret is
     *  shown once, when it is made or rotated, and never comes back. Removing it is refused (409) while a
     *  flow names it or while organisations may not add endpoints. */
    announcementEndpoint: {
      get: () => get<DeploymentAnnouncementEndpoint | null>("/operator/announcement-endpoint"),
      set: (settings: DeploymentAnnouncementEndpointSettings) =>
        put<DeploymentAnnouncementEndpointWritten>("/operator/announcement-endpoint", settings),
      rotate: () =>
        post<DeploymentAnnouncementEndpointWritten>("/operator/announcement-endpoint/signing-secret"),
      remove: () => remove("/operator/announcement-endpoint"),
    },
    /** The receiver every organisation's call detail records are sent to. Its token goes in and never comes
     *  back out; the signing secret comes back once, when it is made or rotated. */
    cdrDelivery: {
      get: () => get<DeploymentCdrDelivery>("/operator/cdr-delivery"),
      set: (settings: DeploymentCdrDeliverySettings) =>
        put<RecordingDeliveryWritten<DeploymentCdrDelivery>>("/operator/cdr-delivery", settings),
      rotate: () => post<RecordingDeliveryWritten<DeploymentCdrDelivery>>("/operator/cdr-delivery/signing-secret"),
      remove: () => remove("/operator/cdr-delivery"),
      /** Every receiver's deliveries, newest first. */
      deliveries: (query: CdrDeliveryQuery = {}) => get<CdrDelivery[]>(`/operator/cdr-deliveries${cdrDeliveryQuery(query)}`),
      /** Send one delivery again; refused (409) while it is still queued. */
      resend: (id: number) => post<null>(`/operator/cdr-deliveries/${id}/resend`),
      /** Queue every record from a point on for a receiver again; answers how many deliveries were queued. */
      resendFrom: (from: CdrResendFrom) => post<{ queued: number }>("/operator/cdr-deliveries/resend-from", from),
    },
    /** Every organisation's call detail records, or one's. */
    cdrs: {
      list: (query: string) => get<CdrPage>(`/operator/cdrs${query}`),
    },
    /** The receiver every organisation's recorded calls are sent to. Its token goes in and never comes back
     *  out; the signing secret comes back once, when it is made or rotated. */
    recordingDelivery: {
      get: () => get<DeploymentRecordingDelivery>("/operator/recording-delivery"),
      set: (settings: DeploymentRecordingDeliverySettings) =>
        put<RecordingDeliveryWritten<DeploymentRecordingDelivery>>("/operator/recording-delivery", settings),
      rotate: () =>
        post<RecordingDeliveryWritten<DeploymentRecordingDelivery>>("/operator/recording-delivery/signing-secret"),
      remove: () => remove("/operator/recording-delivery"),
    },
    /** The deployment's brand. A refused value is a 422 saying which and why. */
    branding: {
      get: () => get<Branding>("/operator/branding"),
      set: (settings: BrandSettings) => put<Branding>("/operator/branding", settings),
      /** The image's type is read from its bytes (PNG, WebP or SVG, at most 256 KiB), not from the file's. */
      setMark: (file: Blob) =>
        request<Branding>("PUT", "/operator/branding/mark", {
          raw: file,
          contentType: file.type || "application/octet-stream",
        }),
      /** Back to the stock mark. */
      clearMark: () => request<Branding>("DELETE", "/operator/branding/mark"),
      /** One of the brand's files, its type read from its bytes: a logo is PNG, WebP or SVG and a favicon ICO,
       *  PNG or SVG, each at most 256 KiB; a font is WOFF2, at most 1 MiB. */
      setAsset: (kind: BrandAssetKind, file: Blob) =>
        request<Branding>("PUT", `/operator/branding/assets/${kind}`, {
          raw: file,
          contentType: file.type || "application/octet-stream",
        }),
      /** Remove one of the brand's files. */
      clearAsset: (kind: BrandAssetKind) => request<Branding>("DELETE", `/operator/branding/assets/${kind}`),
    },
    /** What an invite to become an operator says; needs no session, and the token travels in a body. */
    joinInvite: (invite: string) => post<OperatorInviteDetails>("/operator/join/invite", { invite }),
    /** Accept an invite to become an operator and be signed in as them. */
    join: (invite: string, name: string, password: string) =>
      post<OperatorMe>("/operator/join", { invite, name, password }),
  },

  extensions: {
    list: () => get<Extension[]>("/extensions"),
    create: (extension: NewExtension) => post<Extension>("/extensions", extension),
    rename: (number: string, name: string) => put<Extension>(`/extensions/${segment(number)}`, { name }),
    remove: (number: string) => remove(`/extensions/${segment(number)}`),
    /** Give the extension the mailbox of its own back; taking it away is deleting the mailbox. */
    createMailbox: (number: string) => post<Mailbox>(`/extensions/${segment(number)}/mailbox`, {}),
    /** Which extensions' phones are registered right now; one not listed is offline. */
    registrations: () => get<ExtensionRegistration[]>("/extensions/registrations"),
    /** Which devices of each IMS line are registered to the IMS, as the S-CSCF reported. */
    imsRegistrations: () => get<ImsLineRegistrations[]>("/extensions/ims-registrations"),
    /** Who holds the extension, or null for nobody. */
    setHolder: (number: string, holder: string | null) =>
      put<Extension>(`/extensions/${segment(number)}/holder`, { holder }),
    /** The number calls from the extension show, one of the organisation's own, or null for the trunk's own. */
    setOutboundCallerId: (number: string, outboundCallerId: string | null) =>
      put<Extension>(`/extensions/${segment(number)}/outbound-caller-id`, { outbound_caller_id: outboundCallerId }),
    /** The outbound flow calls from the extension run: one of the organisation's outbound flows, or null for
     *  the organisation's own. */
    setOutboundFlow: (number: string, outboundFlowId: string | null) =>
      put<Extension>(`/extensions/${segment(number)}/outbound-flow`, { outbound_flow_id: outboundFlowId }),
    /** Switch registration off or on for the extension. Off, its phone is refused and the bindings it holds are
     *  dropped; its password is kept, so on again it registers with the one it has. */
    setRegistration: (number: string, allowed: boolean) =>
      put<Extension>(`/extensions/${segment(number)}/registration`, { allowed }),
    /** Put the extension on do-not-disturb, or take it off. A member may for an extension they hold. */
    setDoNotDisturb: (number: string, on: boolean) =>
      put<Extension>(`/extensions/${segment(number)}/do-not-disturb`, { on }),
    /** Withhold the extension's caller ID by default, or present it. A member may for an extension they hold. */
    setWithholdCallerId: (number: string, on: boolean) =>
      put<Extension>(`/extensions/${segment(number)}/withhold-caller-id`, { on }),
    /** Reject calls from anonymous callers, or take them. A member may for an extension they hold. */
    setRejectAnonymous: (number: string, on: boolean) =>
      put<Extension>(`/extensions/${segment(number)}/reject-anonymous`, { on }),
    /** Say where the extension forwards its calls. A member may for an extension they hold. */
    setForwarding: (number: string, forwarding: CallForwarding) =>
      put<Extension>(`/extensions/${segment(number)}/forwarding`, forwarding),
  },

  /** The organisation's Arnacon connection and the extensions an app identity calls as. Binding is refused
   *  (409) on a deployment with no app domain (`arnacon_not_enabled`) and for an identity another extension
   *  holds, in any organisation (`arnacon_identity_taken`). */
  arnacon: {
    get: () => get<ArnaconConnection>("/arnacon"),
    bind: (extension: string, identity: string) =>
      put<ArnaconLine>(`/arnacon/lines/${segment(extension)}`, { identity }),
    unbind: (extension: string) => remove(`/arnacon/lines/${segment(extension)}`),
  },

  /** The organisation's Microsoft Teams connection and the extensions that ring a Teams user. Binding is
   *  refused (409) until the operator has connected the organisation (`teams_not_connected`) and on a
   *  deployment that is no Teams SBC (`teams_not_enabled`). */
  teams: {
    get: () => get<TeamsConnection>("/teams"),
    bind: (extension: string, number: string) => put<TeamsLine>(`/teams/lines/${segment(extension)}`, { number }),
    unbind: (extension: string) => remove(`/teams/lines/${segment(extension)}`),
  },

  /** The numbers the organisation takes WhatsApp Business Calling calls on, bound from the numbers it owns.
   *  Binding is refused (409 `whatsapp_not_enabled`) on a deployment that takes no WhatsApp calls, and (422)
   *  for a number the organisation does not own. */
  whatsapp: {
    get: () => get<WhatsAppConnection>("/whatsapp"),
    /** Binds a number, optionally with Meta's SIP password for it (write-only; binding again without one keeps
     *  the stored password). */
    bind: (number: string, password?: string) =>
      put<WhatsAppNumber>(`/whatsapp/numbers/${segment(number)}`, password ? { password } : {}),
    unbind: (number: string) => remove(`/whatsapp/numbers/${segment(number)}`),
  },

  /** The organisation's API tokens, which programs use to reach its MCP endpoint. */
  tokens: {
    list: () => get<ApiToken[]>("/tokens"),
    issue: (token: NewApiToken) => post<IssuedApiToken>("/tokens", token),
    revoke: (id: string) => remove(`/tokens/${segment(id)}`),
  },
  /** The SIP credentials extensions' phones register with. */
  credentials: {
    list: () => get<CredentialState[]>("/credentials"),
    issue: (number: string) => post<IssuedCredential>(`/extensions/${segment(number)}/credential`),
    revoke: (number: string) => remove(`/extensions/${segment(number)}/credential`),
    /** One credential per phone or app on an extension, beside its main one: each revoked alone. */
    devices: {
      list: (number: string) => get<DeviceCredential[]>(`/extensions/${segment(number)}/credentials`),
      issue: (number: string, device: NewDeviceCredential) =>
        post<IssuedDeviceCredential>(`/extensions/${segment(number)}/credentials`, device),
      revoke: (number: string, id: string) =>
        remove(`/extensions/${segment(number)}/credentials/${segment(id)}`),
    },
  },

  /** One-time links that set a phone up with an extension's credential. */
  provisioning: {
    issue: (number: string) => post<IssuedProvisioningLink>(`/extensions/${segment(number)}/provisioning`),
  },

  /** The SIP connections to carriers. A trunk's password goes in and never comes back. */
  trunks: {
    list: () => get<Trunk[]>("/trunks"),
    get: (id: string) => get<Trunk>(`/trunks/${segment(id)}`),
    create: (settings: TrunkSettings) => post<Trunk>("/trunks", settings),
    update: (id: string, settings: TrunkSettings) => put<Trunk>(`/trunks/${segment(id)}`, settings),
    remove: (id: string) => remove(`/trunks/${segment(id)}`),
    /** Each registering trunk's outbound-registration state, by trunk id. */
    registrations: () => get<TrunkRegistration[]>("/trunks/registrations"),
    /** Each trunk's health from siphon-sip's OPTIONS probes, as this node sees it. */
    health: () => get<Reading<TrunkHealth[]>>("/trunks/health"),
    /** The numbers the organisation owns, and which trunk each is assigned to. */
    numbers: {
      list: () => get<OrganisationNumber[]>("/trunks/numbers"),
      add: (entry: NumberEntry) => post<OrganisationNumber>("/trunks/numbers", entry),
      assign: (id: string, trunk: string | null) => put<OrganisationNumber>(`/trunks/numbers/${segment(id)}`, { trunk }),
      remove: (id: string) => remove(`/trunks/numbers/${segment(id)}`),
    },
    /** Say which of the trunk's own numbers a call out shows, or null for the carrier's choice. */
    setPresentedNumber: (id: string, presentedNumber: string | null) =>
      put<Trunk>(`/trunks/${segment(id)}/presented-number`, { presented_number: presentedNumber }),
  },

  prompts: {
    list: () => get<Prompt[]>("/prompts"),
    upload: (name: string, file: Blob) =>
      request<Prompt>("POST", `/prompts?name=${segment(name)}`, { raw: file, contentType: "audio/wav" }),
    /** The prompt keeps its id and name, so whatever plays it plays the new audio. */
    replaceAudio: (id: string, file: Blob) =>
      request<Prompt>("PUT", `/prompts/${segment(id)}/audio`, { raw: file, contentType: "audio/wav" }),
    rename: (id: string, name: string) => put<Prompt>(`/prompts/${segment(id)}`, { name }),
    remove: (id: string) => remove(`/prompts/${segment(id)}`),
    audioUrl: (id: string) => appUrl(`/api/v1/prompts/${segment(id)}/audio`),
    /** Spoken from text by a configured voice. Only the text leaves the machine, and the prompt it makes
     *  is an ordinary prompt: the same library, the same audio endpoint. */
    fromText: (name: string, voiceId: string, text: string) =>
      post<Prompt>(`/prompts/from-text?name=${segment(name)}`, { voice_id: voiceId, text }),
    /** The same, over a prompt that exists: it keeps its id and name. */
    replaceAudioFromText: (id: string, voiceId: string, text: string) =>
      put<Prompt>(`/prompts/${segment(id)}/audio/from-text`, { voice_id: voiceId, text }),
  },

  /** The organisation's own mail server, and the instance default it overrides. */
  mail: {
    get: () => get<OrganisationMail>("/mail"),
    set: (settings: MailTransportSettings) => put<MailTransport>("/mail", settings),
    remove: () => remove("/mail"),
    /** Sends a fixed test message through whichever server applies. */
    test: (to: string) => post<MailTestSent>("/mail/test", { to }),
  },

  /** Whether this deployment runs voice bots of its own, and what each job of one sends off the machine.
   *  The same answer for every organisation on the instance, so it is its own route rather than a field of
   *  a bot. */
  voiceRuntime: {
    get: () => get<VoiceRuntimeHosting>("/voice-runtime"),
  },

  /** The organisation's voice bots, by name. A bot's secret goes in and never comes back out, and
   *  `create` answers 200 with the bot rather than 201. */
  voiceBots: {
    list: () => get<VoiceBot[]>("/voice-bots"),
    /** What each `context` setting sends, in the server's words, for the picker. */
    contexts: () => get<VoiceBotContextDescription[]>("/voice-bot-contexts"),
    media: () => get<VoiceBotMediaDescription[]>("/voice-bot-media"),
    audio: () => get<AudioSettingDescription[]>("/voice-bot-audio"),
    get: (id: string) => get<VoiceBot>(`/voice-bots/${segment(id)}`),
    create: (settings: VoiceBotSettings) => post<VoiceBot>("/voice-bots", settings),
    update: (id: string, settings: VoiceBotSettings) => put<VoiceBot>(`/voice-bots/${segment(id)}`, settings),
    remove: (id: string) => remove(`/voice-bots/${segment(id)}`),
  },

  /** The organisation's announcement endpoints, by name. Requests to one are signed: `create` and
   *  `rotateSigningSecret` answer 200 with the endpoint and its signing secret, **once**, and no other answer
   *  carries it. `create` answers 200 rather than 201. `test` asks the endpoint for audio once and
   *  always answers 200 for one that exists: whether it played is in the answer. */
  announcementEndpoints: {
    list: () => get<AnnouncementEndpoint[]>("/announcement-endpoints"),
    get: (id: string) => get<AnnouncementEndpoint>(`/announcement-endpoints/${segment(id)}`),
    create: (settings: AnnouncementEndpointSettings) =>
      post<AnnouncementEndpointWithSecret>("/announcement-endpoints", settings),
    update: (id: string, settings: AnnouncementEndpointSettings) =>
      put<AnnouncementEndpoint>(`/announcement-endpoints/${segment(id)}`, settings),
    remove: (id: string) => remove(`/announcement-endpoints/${segment(id)}`),
    rotateSigningSecret: (id: string) =>
      post<AnnouncementEndpointWithSecret>(`/announcement-endpoints/${segment(id)}/signing-secret`),
    test: (id: string) => post<AnnouncementEndpointTest>(`/announcement-endpoints/${segment(id)}/test`),
  },

  /** The announcement endpoint the operator provides, as this organisation sees it: its id, name and whether
   *  the organisation may add its own, or null while none is set. Not a row of `announcementEndpoints`. */
  providedAnnouncementEndpoint: {
    get: () => get<ProvidedAnnouncementEndpoint | null>("/provided-announcement-endpoint"),
  },

  /** The voice bot the operator provides, as this organisation sees it: its name, or null while none is
   *  set. Not a row of `voiceBots`, because nothing an organisation does can change or name it. */
  providedVoiceBot: {
    get: () => get<ProvidedVoiceBot | null>("/provided-voice-bot"),
  },

  /** Where the organisation's recorded calls are sent, with the same secrecy as the operator's, and the
   *  uploads waiting or done: a dead one is kept and can be sent again. */
  /** Call detail records, pulled by cursor. */
  cdrs: {
    list: (query: string) => get<CdrPage>(`/cdrs${query}`),
  },
  /** Where the organisation's call detail records are sent, and the deliveries waiting or done. */
  cdrDelivery: {
    get: () => get<CdrDeliveryRead>("/cdr-delivery"),
    set: (settings: CdrDeliverySettings) =>
      put<RecordingDeliveryWritten<CdrDeliveryRead>>("/cdr-delivery", settings),
    rotate: () => post<RecordingDeliveryWritten<CdrDeliveryRead>>("/cdr-delivery/signing-secret"),
    remove: () => remove("/cdr-delivery"),
    deliveries: (query: CdrDeliveryQuery = {}) => get<CdrDelivery[]>(`/cdr-deliveries${cdrDeliveryQuery(query)}`),
    resend: (id: number) => post<null>(`/cdr-deliveries/${id}/resend`),
  },
  recordingDelivery: {
    get: () => get<RecordingDeliveryRead>("/recording-delivery"),
    set: (settings: RecordingDeliverySettings) =>
      put<RecordingDeliveryWritten<RecordingDeliveryRead>>("/recording-delivery", settings),
    rotate: () => post<RecordingDeliveryWritten<RecordingDeliveryRead>>("/recording-delivery/signing-secret"),
    remove: () => remove("/recording-delivery"),
    uploads: (state?: RecordingUploadState) =>
      get<RecordingUpload[]>(state ? `/recording-deliveries?state=${state}` : "/recording-deliveries"),
    resend: (callId: string) => post<null>(`/recording-deliveries/${callId}/resend`),
  },
  /** The organisation's transcriber: where a transcribed call's audio is streamed, and the secret a
   *  posted transcript is proved with. The secret goes in and never comes back out, and the answer carries
   *  the sentences that say what crosses that address — so a page cannot show the host without them. */
  transcriber: {
    get: () => get<TranscriberSettingsRead>("/transcriber"),
    set: (settings: TranscriberSettings) => put<TranscriberSettingsRead>("/transcriber", settings),
    remove: () => remove("/transcriber"),
  },

  /** The organisation's translator: the service a later flow step will dial with both parties of a call.
   *  **Nothing translates a call yet.** The secret goes in and never comes back out, and the answer says
   *  whether the operator provides a translator and whether the organisation may set its own (a save is
   *  otherwise a 409 `translators_provided_by_deployment`). */
  translator: {
    get: () => get<TranslatorSettingsRead>("/translator"),
    set: (settings: TranslatorSettings) => put<TranslatorSettingsRead>("/translator", settings),
    remove: () => remove("/translator"),
  },

  /** The AI providers an organisation configures for itself, and the voices on them. A provider's key
   *  goes in and never comes back out. */
  ai: {
    /** What this build can speak to, and what each kind's form needs. */
    kinds: () => get<AiProviderKindDescription[]>("/ai/provider-kinds"),
    providers: () => get<AiProvider[]>("/ai/providers"),
    createProvider: (settings: AiProviderSettings) => post<AiProvider>("/ai/providers", settings),
    updateProvider: (id: string, settings: AiProviderSettings) =>
      put<AiProvider>(`/ai/providers/${segment(id)}`, settings),
    removeProvider: (id: string) => remove(`/ai/providers/${segment(id)}`),
    voices: () => get<AiVoice[]>("/ai/voices"),
    createVoice: (settings: AiVoiceSettings) => post<AiVoice>("/ai/voices", settings),
    updateVoice: (id: string, settings: AiVoiceSettings) => put<AiVoice>(`/ai/voices/${segment(id)}`, settings),
    removeVoice: (id: string) => remove(`/ai/voices/${segment(id)}`),
    models: () => get<AiModel[]>("/ai/models"),
    createModel: (settings: AiModelSettings) => post<AiModel>("/ai/models", settings),
    updateModel: (id: string, settings: AiModelSettings) => put<AiModel>(`/ai/models/${segment(id)}`, settings),
    removeModel: (id: string) => remove(`/ai/models/${segment(id)}`),
  },

  recordings: {
    /** The parts a call was recorded in. An empty list is the ordinary answer: a call is recorded only
     *  where its flow had a Record step in it. This is the metadata, which an operator acting as the
     *  organisation may read. */
    parts: (callId: string) =>
      get<import("./types").CallRecordingPart[]>(`/calls/${segment(callId)}/recording`),
    /** One part's audio, as a URL rather than a promise: the `<audio>` element and the download link
     *  take it and the browser sends the cookie, exactly as a voicemail message's does. */
    audioUrl: (callId: string, position: number) =>
      appUrl(`/api/v1/calls/${segment(callId)}/recording/${position}`),
    /** Delete every part of a call's recording. */
    remove: (callId: string) => remove(`/calls/${segment(callId)}/recording`),
    /** The organisation's recordings across calls, newest first; `query` is from `recordingsQuery`. */
    list: (query: string) => get<import("./types").RecordingPage>(`/recordings${query}`),
    /** One recording and its call. */
    get: (id: string) => get<import("./types").Recording>(`/recordings/${segment(id)}`),
    /** A recording's audio, as a URL for the `<audio>` element and the download link. */
    fileUrl: (id: string) => appUrl(`/api/v1/recordings/${segment(id)}/audio`),
  },
  transcripts: {
    /** A call's transcript. 404 is the ordinary answer: a call is transcribed only where its flow had a
     *  Transcribe step in it. */
    get: (callId: string) => get<CallTranscript>(`/calls/${segment(callId)}/transcript`),
  },

  mailboxes: {
    messages: (id: string) => get<import("./types").VoicemailMessage[]>(`/mailboxes/${segment(id)}/messages`),
    messageAudio: (id: string, message: string) =>
      appUrl(`/api/v1/mailboxes/${segment(id)}/messages/${segment(message)}/audio`),
    removeMessage: (id: string, message: string) => remove(`/mailboxes/${segment(id)}/messages/${segment(message)}`),
    list: () => get<Mailbox[]>("/mailboxes"),
    create: (settings: MailboxSettings) => post<Mailbox>("/mailboxes", settings),
    update: (id: string, settings: MailboxSettings) => put<Mailbox>(`/mailboxes/${segment(id)}`, settings),
    /** Give a shared mailbox to exactly these users, replacing whoever had it. */
    setMembers: (id: string, members: string[]) => put<Mailbox>(`/mailboxes/${segment(id)}/members`, { members }),
    remove: (id: string) => remove(`/mailboxes/${segment(id)}`),
  },

  schedules: {
    list: () => get<ScheduleRecord[]>("/schedules"),
    get: (id: string) => get<ScheduleRecord>(`/schedules/${segment(id)}`),
    create: (schedule: Schedule) => post<ScheduleRecord>("/schedules", schedule),
    update: (id: string, schedule: Schedule) => put<ScheduleRecord>(`/schedules/${segment(id)}`, schedule),
    remove: (id: string) => remove(`/schedules/${segment(id)}`),
    status: (id: string) => get<ScheduleStatus>(`/schedules/${segment(id)}/status`),
    force: (id: string, forced: ScheduleOutcome, reset: OverrideReset) =>
      put<ScheduleRecord>(`/schedules/${segment(id)}/override`, { forced, reset }),
    clearOverride: (id: string) => request<ScheduleRecord>("DELETE", `/schedules/${segment(id)}/override`),
  },

  featureCodes: {
    list: () => get<FeatureCode[]>("/feature-codes"),
    create: (settings: FeatureCodeSettings) => post<FeatureCode>("/feature-codes", settings),
    // `segment` is load-bearing here rather than tidy: a code holds `*` or `#`, and a raw `#` in a URL
    // would start the fragment and never reach the server at all.
    update: (code: string, settings: FeatureCodeSettings) =>
      put<FeatureCode>(`/feature-codes/${segment(code)}`, settings),
    remove: (code: string) => remove(`/feature-codes/${segment(code)}`),
  },
  directory: () => get<Choices>("/directory"),
  /** The organisation's identity provider. An administrator's; saving it fetches the provider's metadata first,
   *  and one that cannot be used is a 422 saying why. */
  identityProvider: {
    get: () => get<IdentityProviderState>("/identity-provider"),
    set: (settings: IdentityProviderSettings) => put<IdentityProviderState>("/identity-provider", settings),
    remove: () => remove("/identity-provider"),
  },
  permissionGroups: {
    sections: () => get<Section[]>("/permission-groups/sections"),
    list: () => get<PermissionGroup[]>("/permission-groups"),
    get: (id: string) => get<PermissionGroup>(`/permission-groups/${segment(id)}`),
    create: (settings: PermissionGroupSettings) => post<PermissionGroup>("/permission-groups", settings),
    update: (id: string, settings: PermissionGroupSettings) =>
      put<PermissionGroup>(`/permission-groups/${segment(id)}`, settings),
    setMembers: (id: string, members: string[]) =>
      put<PermissionGroup>(`/permission-groups/${segment(id)}/members`, { members }),
    remove: (id: string) => remove(`/permission-groups/${segment(id)}`),
  },
  toggles: {
    list: () => get<Toggle[]>("/toggles"),
    create: (name: string, on: boolean) => post<Toggle>("/toggles", { name, on }),
    update: (id: string, name: string, on: boolean) => put<Toggle>(`/toggles/${segment(id)}`, { name, on }),
    remove: (id: string) => remove(`/toggles/${segment(id)}`),
  },

  queues: {
    list: () => get<QueueRecord[]>("/queues"),
    create: (settings: QueueSettings) => post<QueueRecord>("/queues", settings),
    update: (id: string, settings: QueueSettings) => put<QueueRecord>(`/queues/${segment(id)}`, settings),
    remove: (id: string) => remove(`/queues/${segment(id)}`),
    /** Every queue with a phone the signed-in user may see, each with those phones' logins: a member's own. */
    agents: () => get<QueueAgents[]>("/queues/agents"),
    /** Log a phone in to a queue or out of it, or start or end its break. */
    setAgent: (id: string, extension: string, change: AgentChange) =>
      put<AgentLogin>(`/queues/${segment(id)}/agents/${segment(extension)}`, change),
  },

  flows: {
    list: () => get<FlowSummary[]>("/flows"),
    get: (id: string) => get<FlowRecord>(`/flows/${segment(id)}`),
    create: (name: string, direction: FlowDirection) =>
      post<FlowRecord>("/flows", { name, direction }),
    saveDraft: (id: string, revision: number, flow: Flow) =>
      put<FlowRecord>(`/flows/${segment(id)}/draft`, { revision, flow }),
    publish: (id: string, revision: number) =>
      request<PublishOutcome>("POST", `/flows/${segment(id)}/publish`, { body: { revision }, accept: [422] }),
    versions: (id: string) => get<FlowVersion[]>(`/flows/${segment(id)}/versions`),
    version: (id: string, version: number) => get<Flow>(`/flows/${segment(id)}/versions/${version}`),
    makeLive: (id: string, version: number) =>
      request<MakeLiveOutcome>("POST", `/flows/${segment(id)}/versions/${version}/live`, { accept: [422] }),
    remove: (id: string) => remove(`/flows/${segment(id)}`),
    /** Whether the copilot can draft, and what drafting would send. Answered with the disclosure
     *  even when nothing is configured, so the page offering to set a model up says what that
     *  means. */
    copilot: () => get<CopilotAvailability>("/flows/copilot"),
    /** Draft a flow from a description. Answers a document and never saves or publishes one: the
     *  editor saves it through `saveDraft` like any other, so the revision check and the validation
     *  are the same ones a hand-drawn flow goes through. */
    draft: (request: CopilotRequest) => post<CopilotDraft>("/flows/draft", request),
  },

  /** The call history: each call a flow took, how it ended and the path it took, newest first. */
  calls: {
    list: (hours: number, limit: number) => get<CallRecord[]>(`/calls?hours=${hours}&limit=${limit}`),
    /** The calls that are up now: every node's, and for a member only those on their own extensions. */
    live: () => get<LiveCallList>("/calls/live"),
    /** End a call that is up, by its SIP Call-ID. Answered once the call's own actor has hung it up. */
    endLive: (callId: string) => post<null>(`/calls/live/${segment(callId)}/hang-up`),
    /** Switch a live call's translation on or off. Answered once the media engine has accepted the split or
     *  taken it down; refused with 409 when the call is not connected two-party (or is already in that state,
     *  or the engine said no) and 422 when the organisation has no translator or a party has no spoken language. */
    translateLive: (callId: string, on: boolean) =>
      on ? post<null>(`/calls/live/${segment(callId)}/translation`) : remove(`/calls/live/${segment(callId)}/translation`),
    /** Hold a call: nothing about it is deleted by age until it is released. */
    hold: (id: string) => put<CallHold>(`/calls/${segment(id)}/legal-hold`, {}),
    /** Release a hold the organisation placed. Refused (409) for one the operator placed. */
    release: (id: string) => remove(`/calls/${segment(id)}/legal-hold`),
    /** The calls carrying one SIP Call-ID, which is how a recording links to its call. */
    bySipCallId: (sipCallId: string) => get<CallRecord[]>(`/calls?call_id=${encodeURIComponent(sipCallId)}`),
  },

  captures: {
    list: (hours: number, limit: number, kind: ExchangeKind | null) =>
      get<ExchangeSummary[]>(`/captures?hours=${hours}&limit=${limit}${kind ? `&kind=${kind}` : ""}`),
    exchange: (id: string) => get<ExchangeView>(`/captures/exchange?id=${segment(id)}`),
    /** One extension's recent SIP: its registrations, its subscriptions and the calls addressed to it. */
    extension: (number: string, hours: number, limit: number) =>
      get<ExchangeSummary[]>(`/captures/extension?number=${segment(number)}&hours=${hours}&limit=${limit}`),
    /** One trunk's recent SIP: its registration, the keepalives either end sends and its calls. */
    trunk: (id: string, hours: number, limit: number) =>
      get<ExchangeSummary[]>(`/captures/trunk?id=${segment(id)}&hours=${hours}&limit=${limit}`),
    /** The browser downloads this one itself, so it is a URL rather than a call. */
    pcapUrl: (id: string) => appUrl(`/api/v1/captures/exchange.pcap?id=${segment(id)}`),
  },

  validate: (flow: Flow) => post<Validation>("/validate", { flow }),
  simulate: (request: SimulateRequest) => post<Simulation>("/simulate", request),
};
