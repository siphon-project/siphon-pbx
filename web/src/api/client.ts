// The one way the UI talks to siphon-pbx: the same public API an integration uses.

import type { Flow } from "../flow/model";
import type {
  CallRecord,
  CallSummary,
  CallView,
  CredentialState,
  Extension,
  FlowRecord,
  FlowSummary,
  FlowVersion,
  Invitation,
  IssuedCredential,
  InviteDetails,
  Mailbox,
  MailboxSettings,
  MakeLiveOutcome,
  Me,
  OperatorMe,
  Organisation,
  OrganisationRecord,
  OrganisationSystem,
  OverrideReset,
  Prompt,
  PublishOutcome,
  QueueRecord,
  QueueSettings,
  Schedule,
  ScheduleOutcome,
  ScheduleRecord,
  ScheduleStatus,
  SimulateRequest,
  Simulation,
  Status,
  SystemInfo,
  Toggle,
  Validation,
} from "./types";

/** An error the API answered with, or a network failure (status 0). */
export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly body: unknown;

  constructor(status: number, code: string, message: string, body: unknown) {
    super(message);
    this.status = status;
    this.code = code;
    this.body = body;
  }
}

/** Whoever wants to know when a session ends (the app shows the sign-in page). */
let onUnauthorized: (() => void) | null = null;
export function whenUnauthorized(handler: () => void): void {
  onUnauthorized = handler;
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
    response = await fetch(`/api/v1${path}`, { method, headers, body, credentials: "same-origin" });
  } catch (error) {
    throw new ApiError(0, "network", "siphon-pbx cannot be reached", error);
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
  throw new ApiError(
    response.status,
    detail?.code ?? "http",
    detail?.message ?? `the request failed (${response.status})`,
    parsed,
  );
}

const get = <T>(path: string) => request<T>("GET", path);
const post = <T>(path: string, body?: unknown) => request<T>("POST", path, { body });
const put = <T>(path: string, body?: unknown) => request<T>("PUT", path, { body });
const remove = (path: string) => request<null>("DELETE", path);
const segment = encodeURIComponent;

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
  /** The token travels in a body, not the URL, so it stays out of access logs. */
  invite: (invite: string) => post<InviteDetails>("/setup/invite", { invite }),
  setup: (body: SetupRequest) => post<Me>("/setup", body),
  me: () => get<Me>("/session"),
  signIn: (email: string, password: string) => post<Me>("/session", { email, password }),
  signOut: () => remove("/session"),
  /** Ends every other session of the account; this one goes on. A wrong current password is a 403. */
  changePassword: (currentPassword: string, newPassword: string) =>
    put<null>("/session/password", { current_password: currentPassword, new_password: newPassword }),
  organisation: {
    get: () => get<Organisation>("/organisation"),
    update: (organisation: Organisation) => put<Organisation>("/organisation", organisation),
  },
  system: () => get<OrganisationSystem>("/system"),

  /** The operator address only. */
  operator: {
    system: () => get<SystemInfo>("/operator/system"),
    /** Every call, traffic no organisation's flow took included; the same shape as `captures`. */
    captures: {
      list: (hours: number, limit: number) => get<CallSummary[]>(`/operator/captures?hours=${hours}&limit=${limit}`),
      call: (id: string) => get<CallView>(`/operator/captures/call?id=${segment(id)}`),
      pcapUrl: (id: string) => `/api/v1/operator/captures/call.pcap?id=${segment(id)}`,
    },
    setup: (code: string, operator: { name: string; email: string; password: string }) =>
      post<OperatorMe>("/operator/setup", { code, operator }),
    me: () => get<OperatorMe>("/operator/session"),
    signIn: (email: string, password: string) => post<OperatorMe>("/operator/session", { email, password }),
    signOut: () => remove("/operator/session"),
    changePassword: (currentPassword: string, newPassword: string) =>
      put<null>("/operator/session/password", { current_password: currentPassword, new_password: newPassword }),
    organisations: {
      list: () => get<OrganisationRecord[]>("/operator/organisations"),
      get: (id: string) => get<OrganisationRecord>(`/operator/organisations/${segment(id)}`),
      create: (organisation: Organisation) => post<OrganisationRecord>("/operator/organisations", organisation),
      update: (id: string, organisation: Organisation) =>
        put<OrganisationRecord>(`/operator/organisations/${segment(id)}`, organisation),
      addHostname: (id: string, hostname: string) =>
        post<OrganisationRecord>(`/operator/organisations/${segment(id)}/hostnames`, { hostname }),
      removeHostname: (id: string, hostname: string) =>
        remove(`/operator/organisations/${segment(id)}/hostnames/${segment(hostname)}`),
      setSipDomain: (id: string, sipDomain: string | null) =>
        put<OrganisationRecord>(`/operator/organisations/${segment(id)}/sip-domain`, { sip_domain: sipDomain }),
      invite: (id: string, email: string) => post<Invitation>(`/operator/organisations/${segment(id)}/invite`, { email }),
    },
  },

  extensions: {
    list: () => get<Extension[]>("/extensions"),
    create: (extension: Extension) => post<Extension>("/extensions", extension),
    rename: (number: string, name: string) => put<Extension>(`/extensions/${segment(number)}`, { name }),
    remove: (number: string) => remove(`/extensions/${segment(number)}`),
  },

  /** The SIP credentials extensions' phones register with. */
  credentials: {
    list: () => get<CredentialState[]>("/credentials"),
    issue: (number: string) => post<IssuedCredential>(`/extensions/${segment(number)}/credential`),
    revoke: (number: string) => remove(`/extensions/${segment(number)}/credential`),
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
    audioUrl: (id: string) => `/api/v1/prompts/${segment(id)}/audio`,
  },

  mailboxes: {
    list: () => get<Mailbox[]>("/mailboxes"),
    create: (settings: MailboxSettings) => post<Mailbox>("/mailboxes", settings),
    update: (id: string, settings: MailboxSettings) => put<Mailbox>(`/mailboxes/${segment(id)}`, settings),
    remove: (id: string) => remove(`/mailboxes/${segment(id)}`),
  },

  schedules: {
    list: () => get<ScheduleRecord[]>("/schedules"),
    create: (schedule: Schedule) => post<ScheduleRecord>("/schedules", schedule),
    update: (id: string, schedule: Schedule) => put<ScheduleRecord>(`/schedules/${segment(id)}`, schedule),
    remove: (id: string) => remove(`/schedules/${segment(id)}`),
    status: (id: string) => get<ScheduleStatus>(`/schedules/${segment(id)}/status`),
    force: (id: string, forced: ScheduleOutcome, reset: OverrideReset) =>
      put<ScheduleRecord>(`/schedules/${segment(id)}/override`, { forced, reset }),
    clearOverride: (id: string) => request<ScheduleRecord>("DELETE", `/schedules/${segment(id)}/override`),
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
  },

  flows: {
    list: () => get<FlowSummary[]>("/flows"),
    get: (id: string) => get<FlowRecord>(`/flows/${segment(id)}`),
    create: (name: string) => post<FlowRecord>("/flows", { name }),
    saveDraft: (id: string, revision: number, flow: Flow) =>
      put<FlowRecord>(`/flows/${segment(id)}/draft`, { revision, flow }),
    publish: (id: string, revision: number) =>
      request<PublishOutcome>("POST", `/flows/${segment(id)}/publish`, { body: { revision }, accept: [422] }),
    versions: (id: string) => get<FlowVersion[]>(`/flows/${segment(id)}/versions`),
    version: (id: string, version: number) => get<Flow>(`/flows/${segment(id)}/versions/${version}`),
    makeLive: (id: string, version: number) =>
      request<MakeLiveOutcome>("POST", `/flows/${segment(id)}/versions/${version}/live`, { accept: [422] }),
    remove: (id: string) => remove(`/flows/${segment(id)}`),
  },

  /** The call history: each call a flow took, how it ended and the path it took, newest first. */
  calls: {
    list: (hours: number, limit: number) => get<CallRecord[]>(`/calls?hours=${hours}&limit=${limit}`),
  },

  captures: {
    list: (hours: number, limit: number) => get<CallSummary[]>(`/captures?hours=${hours}&limit=${limit}`),
    call: (id: string) => get<CallView>(`/captures/call?id=${segment(id)}`),
    /** The browser downloads this one itself, so it is a URL rather than a call. */
    pcapUrl: (id: string) => `/api/v1/captures/call.pcap?id=${segment(id)}`,
  },

  validate: (flow: Flow) => post<Validation>("/validate", { flow }),
  simulate: (request: SimulateRequest) => post<Simulation>("/simulate", request),
};
