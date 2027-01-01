import type { Locale } from "../i18n";
// Response and request shapes of /api/v1, as the Rust handlers serialize them.

import type { Flow, NumberRange, RejectCause } from "../flow/model";

/** The deployment's brand as every page of the operator address and of an organisation's hostnames reads
 *  it before anyone signs in. A host that is no site gets none. */
export interface StatusBrand {
  product_name: string;
  /** `#rrggbb`, readable under white text. */
  accent: string;
  /** The dark theme's accent, readable under dark text and on the dark surfaces; `null` derives it. */
  accent_dark: string | null;
  gradient_start: string;
  gradient_end: string;
  /** Whether `/api/v1/brand/mark` serves a mark. Kept for an older client; `assets` says the same. */
  has_mark: boolean;
  /** Which files `/api/v1/brand/{kind}` serves; ask for each with `revision`, which counts every change. */
  assets: BrandAssetKind[];
  radius: BrandRadius;
  /** Where an organisation's people find help (`https:` or `mailto:`), or none. */
  support_url: string | null;
  /** Where the product's documentation is (`https:`), or none. */
  docs_url: string | null;
  revision: number;
  /** Whether an organisation's pages show the release. */
  show_release: boolean;
}

/** The files a brand may hold, one of each at most. */
export type BrandAssetKind = "mark" | "logo_light" | "logo_dark" | "favicon" | "favicon_dark" | "font_body" | "font_display";

/** How round the corners are: about half the stock corners, the stock ones, or about twice them. */
export type BrandRadius = "sharp" | "default" | "round";

/** The theme a brand's pages open in for a reader who has not chosen one: the system's own, light or dark. */
export type BrandDefaultTheme = "system" | "light" | "dark";

/** Which site this host is: the operator address, an organisation's hostname, or neither. */
export type Status =
  /** `access_refused`: the deployment's own country and network rules refuse this address, and nothing else
   *  here answers it. */
  | {
      site: "operator";
      setup_required: boolean;
      release: string;
      schema_version: number;
      brand: StatusBrand;
      access_refused: boolean;
    }
  /** `disabled`: the operator has disabled the organisation, and nothing else here answers it.
   *  `access_refused`: the organisation's own access rules, or the deployment's country and network rules,
   *  refuse this address, and nothing else here answers it; `refused_by_deployment` says it is the
   *  deployment's, which only the operator can change. */
  | {
      site: "organisation";
      release: string;
      schema_version: number;
      brand: StatusBrand;
      disabled: boolean;
      access_refused: boolean;
      refused_by_deployment: boolean;
    }
  | { site: "unknown" };

/** What an operator sets of the brand: everything but its mark. */
export interface BrandSettings {
  /** 1 to 40 characters. */
  product_name: string;
  /** `#rrggbb`; refused unless white text on it reaches 4.5:1. */
  accent: string;
  /** `#rrggbb` for the dark theme, refused unless it reaches 4.5:1 against the dark theme's text on it and
   *  its surfaces; `null` or empty derives it from `accent`. */
  accent_dark: string | null;
  gradient_start: string;
  gradient_end: string;
  /** What siphon-sip calls itself in `Server` and `User-Agent`: SIP's product grammar, no scanner signature. */
  sip_product: string;
  show_release: boolean;
  radius: BrandRadius;
  /** The theme a page opens in for a reader who has not chosen one; their own choice always wins. Left
   *  out, as by a client written before it existed, it is `system`. */
  default_theme: BrandDefaultTheme;
  /** `https:` or `mailto:`, at most 512 characters; `null` or empty for no link. */
  support_url: string | null;
  /** `https:`, at most 512 characters; `null` or empty for no link. */
  docs_url: string | null;
}

/** The stored mark: its type as read from its own bytes, and its digest, which is its entity tag. */
export interface BrandMark {
  content_type: "image/png" | "image/webp" | "image/svg+xml";
  sha256: string;
  bytes: number;
}

/** One of the brand's stored files, its type read from its own bytes. */
export interface BrandAsset {
  kind: BrandAssetKind;
  content_type: "image/png" | "image/webp" | "image/svg+xml" | "image/x-icon" | "font/woff2";
  sha256: string;
  bytes: number;
}

/** The brand as the operator's Branding page reads it, with the stock brand to go back to. */
export interface Branding extends BrandSettings {
  /** The mark among `assets`, kept for an older client. */
  mark: BrandMark | null;
  assets: BrandAsset[];
  revision: number;
  defaults: BrandSettings;
}

export interface Organisation {
  name: string;
  time_zone: string;
}

/** How an organisation's people dial: the country they are in, the prefixes that take a call out of it,
 *  and the numbers that mean something special. Mirrors `siphon_pbx_flow::numbers::NumberPlan`. */
export interface NumberPlan {
  /** The organisation's own country calling code, without a `+`. */
  country_code: string;
  /** What is dialled before a number in the same country, empty in a country that has none. */
  national_prefix: string;
  /** What is dialled before a number in another country. */
  international_prefix: string;
  /** Numbers that reach the emergency services, exactly as they are dialled. */
  emergency_numbers: string[];
  /** Prefixes of the national number that charge the caller a premium. */
  premium_prefixes: string[];
  /** The digits in the longest extension number (2 to 6). A bare number up to this long that nobody owns
   *  is a wrong extension, not a call out. */
  extension_digits: number;
}

/** One country of the built-in table (`GET /operator/dialling-plans`, `GET /organisation/dialling-plans`):
 *  its conventions as a plan to start from, and its IANA zones. Mirrors `siphon_pbx_flow::countries::Country`. */
export interface CountryPlan {
  /** ISO 3166-1 alpha-2. */
  code: string;
  name: string;
  plan: NumberPlan;
  time_zones: string[];
}

/** What creating an organisation takes: its settings and its dialling plan, which is required. */
export interface NewOrganisation extends Organisation {
  dialling_plan: NumberPlan;
}

/** The flow outbound calls run, null until an administrator has chosen one. */
export interface OutboundFlowState {
  flow_id: string | null;
}

/** The organisation's dialling plan, null until an administrator has set one. */
export interface DiallingPlanState {
  plan: NumberPlan | null;
}

/** What a user of an organisation may do: an administrator sets it up, a member reaches only what is
 *  theirs. The API is what enforces it; the app only decides what to offer. */
export type Role = "admin" | "member";

/**
 * A part of the console an administrator can let a member manage through a permission group. Users,
 * invitations, roles, permission groups, API tokens, access rules, the audit log and captures are not
 * among them: a grant over those would be a way to become an administrator.
 */
export type Section =
  | "flows"
  | "schedules"
  | "prompts"
  | "queues"
  | "extensions"
  | "mailboxes"
  | "calls"
  | "recordings"
  | "feature_codes"
  | "trunks"
  | "settings"
  | "integrations"
  | "data_sharing";

/** A named set of sections and the people who hold them. A member holds the union of their groups'. */
export interface PermissionGroup {
  id: string;
  name: string;
  sections: Section[];
  /** The ids of the users in it. */
  members: string[];
  created_at: string;
}

/** A permission group as created or changed; who is in it is set apart. */
export interface PermissionGroupSettings {
  name: string;
  sections: Section[];
}

/** Which ways in an organisation allows, each its own switch (at least one is on), as the sign-in page needs
 *  them on this hostname (no session) and as the identity provider card saves them. */
export interface SignInMethods {
  password: boolean;
  passkey: boolean;
  oidc: boolean;
}

/** Where the signed-in person stands with the organisation's identity provider. */
export interface LinkStatus {
  /** They are linked to a person at the provider. */
  linked: boolean;
  /** The organisation has a provider and allows signing in through it, so a link can be made. */
  offered: boolean;
  /** Unlinking would leave them a way to sign in that the organisation allows. */
  can_unlink: boolean;
}

/** An identity-provider group mapped to a permission group. */
export interface IdentityProviderGroupMapping {
  idp_group: string;
  permission_group_id: string;
}

/** The organisation's identity provider. The client secret is never returned, only whether there is one. */
export interface IdentityProvider {
  issuer: string;
  client_id: string;
  has_client_secret: boolean;
  methods: SignInMethods;
  auto_create_users: boolean;
  groups_claim: string;
  /** Groups at the provider whose members are administrators here. */
  admin_groups: string[];
  group_mappings: IdentityProviderGroupMapping[];
  created_at: string;
  updated_at: string;
}

/** The identity provider, if configured, with the redirect URI each of the organisation's hostnames has to be
 *  registered under at the provider. */
export interface IdentityProviderState {
  identity_provider: IdentityProvider | null;
  redirect_uris: string[];
}

/** An identity provider as saved. The secret is write-only: absent keeps it, null removes it, a value replaces it. */
export interface IdentityProviderSettings {
  issuer: string;
  client_id: string;
  client_secret?: string | null;
  methods: SignInMethods;
  auto_create_users?: boolean;
  groups_claim?: string;
  admin_groups?: string[];
  group_mappings?: IdentityProviderGroupMapping[];
}

/** What the flow designer picks from, by id and name only: no setting, address or secret. */
export interface Named {
  id: string;
  name: string;
}
export interface ExtensionChoice {
  number: string;
  name: string;
  mailbox: string | null;
}
export interface PromptChoice {
  id: string;
  name: string;
  duration_ms: number;
}
export interface MailboxChoice {
  id: string;
  name: string;
  extension: string | null;
  has_greeting: boolean;
}
export interface ScheduleChoice {
  id: string;
  name: string;
  summary: string[];
  holidays: number;
}
export interface QueueChoice {
  id: string;
  name: string;
  /** The extension numbers of its phone agents. */
  members: string[];
  /** The ids of its voice bot agents. */
  bots: string[];
  max_wait_secs: number;
}
export interface ToggleChoice {
  id: string;
  name: string;
  on: boolean;
}
export interface FeatureCodeChoice {
  code: string;
  name: string;
}
export interface TransferChoice {
  name: string;
  description: string;
}
export interface ProvidedVoiceBotChoice {
  name: string;
  organisations_may_add_bots: boolean;
}
/** `GET /directory`: everything a flow can name. Open to whoever holds `flows`. */
export interface Choices {
  extensions: ExtensionChoice[];
  prompts: PromptChoice[];
  mailboxes: MailboxChoice[];
  schedules: ScheduleChoice[];
  toggles: ToggleChoice[];
  feature_codes: FeatureCodeChoice[];
  queues: QueueChoice[];
  trunks: Named[];
  voice_bots: Named[];
  announcement_endpoints: Named[];
  provided_announcement_endpoint: ProvidedAnnouncementEndpoint | null;
  provided_voice_bot: ProvidedVoiceBotChoice | null;
  transfer_destinations: TransferChoice[];
  flows: FlowChoice[];
  /** The numbers the organisation owns, which an inbound block may claim and a fixed caller ID is chosen from. */
  numbers: NumberChoice[];
}

/** A flow as a go to flow block's picker shows it. */
export interface FlowChoice {
  id: string;
  name: string;
  direction: FlowDirection;
  /** The version that is live, or null while none is published. */
  live_version: number | null;
  /** Whether it is the organisation's default outbound flow. */
  default_outbound: boolean;
}

/** Where a session stands against a required second factor. `not_required`: nothing requires one of the
 *  account. `compliant`: it is required and the account has an authenticator app or a usable passkey.
 *  `exempt`: required, none, but this session came through the organisation's identity provider.
 *  `grace`: required, none, until `deadline`. `enrolment_only`: its time is up, so the session reaches only
 *  what enrolling takes and every other route answers 403 `second_factor_enrolment_required`. */
export type SecondFactorStanding =
  | "not_required"
  | "compliant"
  | "exempt"
  | "grace"
  | "enrolment_only";

/** The second factor requirement on the signed-in account, from `GET /session` and `GET /operator/session`. */
export interface SecondFactorRequirement {
  required: boolean;
  standing: SecondFactorStanding;
  /** When the grace ends, while `standing` is `grace`; null otherwise. */
  deadline: string | null;
}

/** The organisation's second factor requirement, from `GET/PUT /organisation/second-factor-policy`. */
export interface SecondFactorPolicy {
  /** Whether the organisation's users need a second factor, by its own setting or the deployment's. */
  required: boolean;
  /** The deployment requires it of every organisation, so the organisation cannot turn it off (409
   *  `second_factor_required`). */
  required_by_deployment: boolean;
  /** The days an account has to enrol. */
  grace_days: number;
}

/** The signed-in user of an organisation. */
export interface User {
  user_id: string;
  name: string;
  email: string;
  role: Role;
  /** The extensions they hold, by number: a member's voicemail is theirs. */
  extensions: string[];
  /** The sections they may manage beyond their own extensions, voicemail and calls: all of them for an
   *  administrator, the union of their permission groups' for a member. The API enforces it; the console
   *  only decides what to offer. */
  sections: Section[];
  second_factor: SecondFactorRequirement;
}

/** A user as the organisation's list of people shows them. */
export interface OrganisationUser {
  id: string;
  name: string;
  email: string;
  role: Role;
  extensions: string[];
  created_at: string;
  /** Linked to a person at the organisation's identity provider, so they can sign in through it. */
  identity_provider: boolean;
  /** Made an administrator by the provider's groups: the next sign-in takes that back if the provider stops
   *  saying so. False for a role an administrator set by hand, which no sign-in touches. */
  admin_from_identity_provider: boolean;
  /** The names of the permission groups the provider put them in, taken back the same way. A group an
   *  administrator put them in by hand is not listed and is never taken back. */
  identity_provider_groups: string[];
  /** The language they speak on a call, a BCP 47 tag such as `en`, `zh-Hant` or `es-419`, or null while
   *  nobody has said. Not the language the console speaks to them. */
  spoken_language: string | null;
  /** Their authenticator app is on. Read-only: resetting a lost factor is `siphon-pbx operator
   *  reset-second-factor`. */
  second_factor: boolean;
  /** How many passkeys they can sign in with now (made for the organisation's first hostname). */
  passkeys: number;
}

/** A spoken language to set, or null to clear it. */
export interface SpokenLanguageChoice {
  spoken_language: string | null;
}

/** An invite to join the organisation that nobody has used yet. Its link is never shown again. */
export interface OpenInvite {
  id: string;
  email: string;
  role: Role;
  /** The administrator who made it, while they are still a user here. */
  invited_by: string | null;
  expires_at: string;
}

/** Everybody in the organisation, and everybody invited to it. */
export interface People {
  users: OrganisationUser[];
  invites: OpenInvite[];
}

/**
 * What became of emailing an invite's link to the invited address: the mail server took it, none is set
 * up, or it refused or could not be reached. The invite is made and its link shown in every case.
 */
export type Emailed = "sent" | "not_configured" | "failed";

/** An invite to join the organisation just made, with the link shown this once. */
export interface UserInvitation {
  id: string;
  email: string;
  role: Role;
  expires_at: string;
  link: string;
  emailed: Emailed;
  /** What went wrong, the mail server's own reply included. Only with `failed`. */
  email_error?: string;
}

/** What an invite to join the organisation says, read before it is accepted. */
export interface UserInviteDetails {
  email: string;
  role: Role;
  organisation: Organisation;
  expires_at: string;
}

export interface Me {
  /** Absent when an operator is acting as the organisation: they have no account in it. */
  user?: User;
  organisation: Organisation;
  /** Present when an operator is acting as this organisation, for the banner and the carve-outs. */
  view?: ViewInfo;
  /** The language the signed-in user chose, or null when they have not (always, for an operator acting as
   *  the organisation). */
  locale: Locale | null;
  /** The language the organisation's people see until they choose one, or null when it has not said. */
  default_locale: Locale | null;
  /** The language the signed-in user speaks on a call, or null when they have not said (always, for an
   *  operator acting as the organisation). Not `locale`: that is the language the app speaks to them. */
  spoken_language: string | null;
}

/** A language, or null to clear a choice and fall back to the next one in line. */
export interface LocaleChoice {
  locale: Locale | null;
}

/** Who is acting as an organisation from the operator console, and until when. */
export interface ViewInfo {
  operator: string;
  expires_at: string;
}

/** A one-time link into an organisation, made at the operator console. */
export interface ViewLink {
  link: string;
  expires_at: string;
}

/** An operator: runs this siphon-pbx and the organisations on it, at the operator address. */
export interface Operator {
  operator_id: string;
  name: string;
  email: string;
}

export interface OperatorMe {
  operator: Operator;
  /** The language the operator chose, or null when they have not. */
  locale: Locale | null;
  second_factor: SecondFactorRequirement;
}

/** One operator, as the list of operators shows them. All operators are equal. */
export interface OperatorRecord {
  id: string;
  name: string;
  email: string;
  created_at: string;
}

/** What an invite to become an operator says, read at the operator address before it is accepted. */
export interface OperatorInviteDetails {
  email: string;
  /** The name of the operator who issued it. */
  invited_by: string;
  expires_at: string;
}

/** A right password for an account with two-step sign-in on: no session yet, only the pending sign-in a
 *  code completes before it expires. */
export interface PendingSignIn {
  pending: string;
  expires_at: string;
}

export interface SecondFactorAsked {
  second_factor: PendingSignIn;
}

/** What completes a pending sign-in: a code from the authenticator app, or a recovery code. */
export type SecondStep = { code: string } | { recovery_code: string };

/** Whether an account's two-step sign-in is on, and how many of its recovery codes are unused. */
export interface SecondFactorStatus {
  enabled: boolean;
  recovery_codes_left: number;
}

/** An authenticator app's secret just made, as text and as an otpauth link. Shown this once. */
export interface Enrolment {
  secret: string;
  uri: string;
}

/** Recovery codes just made. Shown this once. */
export interface RecoveryCodes {
  recovery_codes: string[];
}

/** A passkey of the signed-in account. `hostname` is what it is made for, its relying party ID: an organisation's
 *  first hostname, with which it signs in on all of them, or the operator address. It is `usable` while that is
 *  still what its account's passkeys are made for; one made for anything else signs in nowhere. */
export interface Passkey {
  id: string;
  name: string;
  hostname: string;
  usable: boolean;
  created_at: string;
  last_used_at: string | null;
}

/** A passkey the browser is told about, its id in base64url. */
export interface CredentialDescriptorJSON {
  type: "public-key";
  id: string;
  transports: string[];
}

/** Options for making a passkey, in WebAuthn's JSON form: every byte string in base64url. */
export interface CreationOptionsJSON {
  rp: { id: string; name: string };
  user: { id: string; name: string; displayName: string };
  challenge: string;
  pubKeyCredParams: { type: "public-key"; alg: number }[];
  timeout: number;
  excludeCredentials: CredentialDescriptorJSON[];
  authenticatorSelection: { residentKey: "required"; requireResidentKey: boolean; userVerification: "required" };
  attestation: "none";
}

/** Options for signing in with a passkey, in WebAuthn's JSON form. */
export interface RequestOptionsJSON {
  challenge: string;
  timeout: number;
  rpId: string;
  allowCredentials: CredentialDescriptorJSON[];
  userVerification: "required";
}

/** A new passkey, in WebAuthn's JSON form. */
export interface RegistrationCredentialJSON {
  id: string;
  rawId: string;
  type: string;
  response: { clientDataJSON: string; attestationObject: string; transports: string[] };
  clientExtensionResults: Record<string, unknown>;
  authenticatorAttachment: string | null;
}

/** A passkey's answer to a sign-in, in WebAuthn's JSON form. */
export interface AssertionCredentialJSON {
  id: string;
  rawId: string;
  type: string;
  response: { clientDataJSON: string; authenticatorData: string; signature: string; userHandle: string | null };
  clientExtensionResults: Record<string, unknown>;
  authenticatorAttachment: string | null;
}

/** An invite neither accepted nor expired. Its link was shown once, when it was issued. */
export interface OpenInvite {
  email: string;
  expires_at: string;
}

/** An organisation as the operator sees it. */
export interface OrganisationRecord extends Organisation {
  id: string;
  hostnames: string[];
  /** The realm the organisation's phones register in, once the operator has given it one. */
  sip_domain: string | null;
  /** The IMS home domain its public identities are in, when it is served through an IMS core. */
  ims_domain: string | null;
  /** The internet-facing P-CSCF its IMS desk phones register through over TLS. */
  ims_pcscf: string | null;
  /** The URI its IMS core takes a conference factory request at; a call to it goes to the core unchanged. */
  conference_factory_uri: string | null;
  /** The operator's own identifier for it, from their own systems; unique across the deployment. */
  external_ref: string | null;
  /** Its Microsoft Teams subdomain label: it is `<label>.<base>` to Teams. Unique across the deployment. */
  teams_label: string | null;
  /** How its people dial. Null only for an organisation created before a plan was required, and not set
   *  since: it cannot read a dialled number until it has one. */
  dialling_plan: NumberPlan | null;
  has_administrator: boolean;
  open_invite: OpenInvite | null;
  /** When the operator disabled it, or null while it is enabled. A disabled organisation takes no new call
   *  and nobody signs in on its hostnames; its data is kept. */
  disabled_at: string | null;
}

/** The deployment as a Microsoft Teams Direct Routing SBC (`GET /operator/teams`). */
export interface TeamsDeployment {
  /** Whether it is one at all: an SBC FQDN is configured. */
  enabled: boolean;
  /** The base FQDN, the carrier trunk Microsoft sends OPTIONS to. */
  sbc_fqdn: string | null;
  /** The Teams listener's port, the carrier trunk's -SIPSignalingPort. */
  port: number;
}

/** An extension that rings a Microsoft Teams user. */
export interface TeamsLine {
  extension: string;
  /** The Teams user's number, E.164: `+` and digits, then `;ext=` and digits on a shared main number. */
  number: string;
}

/** An organisation's Microsoft Teams connection (`GET /teams`). */
export interface TeamsConnection extends TeamsDeployment {
  /** Its subdomain label, once the operator has given it one. */
  label: string | null;
  /** `<label>.<base>`: the domain and the derived trunk its Microsoft 365 tenant adds. */
  fqdn: string | null;
  lines: TeamsLine[];
}

/** A number the organisation takes WhatsApp Business Calling calls on. */
export interface WhatsAppNumber {
  /** The business number, E.164: `+` and digits. */
  number: string;
  created_at: string;
  /** Whether Meta's SIP password for the number is stored, which lets it place calls as well as take them.
   *  The password itself is write-only and never returned. */
  has_password: boolean;
}

/** An organisation's WhatsApp connection (`GET /whatsapp`). */
export interface WhatsAppConnection {
  /** Whether the deployment takes WhatsApp calls at all: Meta's networks are configured. */
  enabled: boolean;
  /** The port of the SIP TLS listener Meta is pointed at. */
  port: number;
  /** The organisation's hostnames, which the listener has a certificate for, the first first. */
  hostnames: string[];
  /** The organisation's SIP domain, when it has one. */
  sip_domain: string | null;
  numbers: WhatsAppNumber[];
}

/** The deployment as an Arnacon app endpoint (`GET /operator/arnacon`). */
export interface ArnaconDeployment {
  /** Whether it is one at all: an app listener domain is configured. */
  enabled: boolean;
  /** The SIP domain of the app listener; an identity is routed under it as `sip:<identity>@<domain>`. */
  domain: string | null;
}

/** An extension an Arnacon app identity calls as. Its app rings beside its phones; calls from the app are not routed yet. */
export interface ArnaconLine {
  extension: string;
  /** The app identity, lower case: an ENS-style name (`alice.example.global`) or a DID (digits only). */
  identity: string;
}

/** An organisation's Arnacon connection (`GET /arnacon`). */
export interface ArnaconConnection extends ArnaconDeployment {
  lines: ArnaconLine[];
}

/** An extension reached through an IMS core: the public identity the S-CSCF hands its calls over for. */
export interface ImsLine {
  extension: string;
  /** In the canonical form the server stores: `sip:`, the user part, the lower-cased host. */
  impu: string;
  /** The subscriber's E.164 number, when it has one. */
  msisdn: string | null;
  /** The desk phone's own private identity, its digest username, when the user has one. */
  desk_impi: string | null;
  /** Whether the desk identity is the one the IMS derives from the public identity, the only one a
   *  Linphone desk phone (no Authorization in its first REGISTER) can register as. */
  desk_impi_derived: boolean;
}

/** One device of an IMS line (the mobile, the desk phone) and its IMS registration, as the S-CSCF reported
 *  it in a third-party REGISTER. */
export interface ImsDevice {
  /** Its `+sip.instance`, else its Contact URI. */
  device: string;
  contact: string;
  /** Which of the line's phones it is, when the REGISTER said which private identity it used. */
  kind: "mobile" | "desk" | null;
  /** The access type it registered over (`3GPP-E-UTRAN-FDD`, `IEEE-802.11`, ...), when the REGISTER said. */
  access: string | null;
  /** `expired`: its registration lapsed without a refresh reaching the PBX. */
  state: "registered" | "deregistered" | "expired";
  /** When it lapses unless refreshed; for a deregistered device, when it was deregistered. */
  expires_at: string;
  updated_at: string;
}

/** An IMS line's devices; `registered` when any of them is. */
export interface ImsLineRegistrations {
  extension: string;
  impu: string;
  registered: boolean;
  devices: ImsDevice[];
}

/** An invite just issued. The link carries its token and is shown this once. */
export interface Invitation {
  email: string;
  expires_at: string;
  link: string;
  emailed: Emailed;
  /** What went wrong, the mail server's own reply included. Only with `failed`. */
  email_error?: string;
}

/** What an invite says, read on the organisation's hostname before it is accepted. */
export interface InviteDetails {
  email: string;
  organisation: Organisation;
  expires_at: string;
}

export interface Instance {
  id: string;
  /** The siphon-pbx node the process runs as; two rows share one only while that node restarts. */
  node_id: string;
  /** Whether this process holds the leader lease, which runs the deployment-wide sweeps. */
  leader: boolean;
  release: string;
  schema_version: number;
  started_at: string;
  last_seen: string;
  /** Whether it serves a siphon-sip, and so takes a share of the trunks to register. */
  registers_trunks: boolean;
  /** The address the other nodes reach it at, when configured. */
  cluster_address: string | null;
}

/** Whether the process that answered takes live calls, and whether siphon-sip's control plane answered it. */
export interface LiveCalls {
  configured: boolean;
  connected: boolean;
}

/** What an organisation is told about the system: the release, and whether calls go live. */
export interface OrganisationSystem {
  release: string;
  live_calls: LiveCalls;
}

/** What the operator is told: every running instance too. */
export interface SystemInfo {
  release: string;
  schema_version: number;
  instances: Instance[];
  live_calls: LiveCalls;
}

/** One reading of one component of the stack, in the only three states it can be in.
 *
 *  `configured` false means siphon-pbx was given no address for that component, so nothing was asked and
 *  nothing is missing. `unavailable` carries the reason it could not be read. `value` is there only when
 *  it was read. A view must draw all three differently: a component nobody configured is not down, one
 *  that did not answer is not idle, and neither of them is a zero. */
export interface Reading<T> {
  configured: boolean;
  unavailable: string | null;
  value: T | null;
}

/** siphon-sip's liveness and how long it has been up. Always 200 while the process is alive, so this says
 *  only that it is running: `draining` is the one that says whether it is taking work. */
export interface SipHealth {
  status: string;
  uptime_seconds: number;
}

/** What siphon-sip says about itself.
 *
 *  `metrics` is siphon-sip's own curated snapshot, handed through untouched. **Its nulls are the point:** a
 *  subsystem this deployment does not run serialises as null rather than as a zero, so a reader shows "no
 *  data" for a null key and never coalesces it. */
export interface SipSystem {
  health: Reading<SipHealth>;
  draining: Reading<boolean>;
  metrics: Reading<Record<string, unknown>>;
}

/** Everything the media engine emitted at one scrape, by series name. A name that is absent is absent, not
 *  zero: the engine withholds its CPU gauge until it has a sample, deliberately, so that it never reports a
 *  misleading zero. */
export interface EngineState {
  alive: boolean;
  ready: boolean;
  draining: boolean;
  series: Record<string, number>;
}

/** One series the media panel draws, named by the API so a rename upstream is one absent tile. */
export interface ShownSeries {
  name: string;
  label: string;
}

/** What the media engine says about itself, and the two things it has no way of saying. */
export interface MediaSystem {
  state: Reading<EngineState>;
  shown: ShownSeries[];
  /** The engine exposes no packet counters at all, so that tile has no source on any deployment. */
  no_packet_counters: boolean;
  /** And no log surface of any kind, only stdout. */
  no_log_surface: boolean;
}

/** How big the configuration is, from the database. */
export interface SystemCounts {
  extensions: number;
  flows: number;
  flows_live: number;
  flow_numbers: number;
  queues: number;
  prompts: number;
  schedules: number;
  mailboxes: number;
  sessions: number;
  schema_version: number;
}

/** What the live adapter is doing, read from this process's own memory rather than over a socket. */
export interface LiveCallCounters {
  configured: boolean;
  connected: boolean;
  connect_failures: number;
  started: number;
  in_progress: number;
  /** Every outcome, including the zeros, so a reader shows zero rather than a gap. */
  ended: [string, number][];
  responses: [string, number][];
  unsupported: [string, number][];
}

/** What siphon-pbx says about itself. */
export interface PbxSystem {
  release: string;
  schema_version: number;
  instances: Reading<Instance[]>;
  counts: Reading<SystemCounts>;
  live_calls: LiveCallCounters;
  /** The Postgres server this process writes to now, as that server sees itself. */
  database: Reading<DatabaseServer>;
  /** Statements retried on a fresh connection since this process started: failovers met, connections lost. */
  database_retries: number;
}

/** What siphon-sip says about itself on one node. `version` is read from its own metrics snapshot. */
export interface NodeSip {
  version: Reading<string>;
  health: Reading<SipHealth>;
  draining: Reading<boolean>;
}

/** What only one node can say about itself. siphon-rtp's release is not in it: the engine exposes none
 *  over its HTTP listener. */
export interface NodeHere {
  sip: NodeSip;
  media: Reading<EngineState>;
  calls: { configured: boolean; connected: boolean; in_progress: number };
}

/** `live`: its heartbeat is current. `unreachable`: live, and it did not answer. `down`: it is in the
 *  registry and its heartbeat stopped. */
export type NodeStatus = "live" | "unreachable" | "down";

/** One node of the cluster. */
export interface ClusterNode {
  node_id: string;
  /** This is the node that answered the request. */
  serving: boolean;
  status: NodeStatus;
  /** Why an unreachable node did not answer. */
  reason: string | null;
  release: string;
  schema_version: number;
  /** Null only for the serving node when it has no registry row. */
  started_at: string | null;
  last_seen: string | null;
  leader: boolean;
  registers_trunks: boolean;
  cluster_address: string | null;
  /** Trunks it holds a running lease on. */
  trunks_owned: number;
  /** Absent for a node that is down or did not answer. */
  here: NodeHere | null;
}

/** Sums over the nodes. */
export interface ClusterTotals {
  nodes: number;
  live: number;
  unreachable: number;
  down: number;
  /** Calls in progress on the nodes that reported. */
  calls_in_progress: number;
  trunks_owned: number;
  /** A live node did not report, so `calls_in_progress` is a floor. */
  partial: boolean;
}

/** The live processes are not all one release and schema. */
export interface ClusterMismatch {
  releases: string[];
  schema_versions: number[];
}

/** The whole cluster as the node that answered sees it. */
export interface ClusterOverview {
  serving_node: string;
  /** The serving node's own release and schema. */
  release: string;
  schema_version: number;
  /** When it was read, by the serving node's clock: what uptimes and heartbeat ages are measured to. */
  read_at: string;
  clustered: boolean;
  /** Live nodes by name, then the ones that are down. */
  nodes: ClusterNode[];
  totals: ClusterTotals;
  mismatch: ClusterMismatch | null;
}

/** A Postgres server as it sees itself: `address` is null over a Unix socket. */
export interface DatabaseServer {
  address: string | null;
  port: number | null;
  /** True when it is a standby, so the writes sent to it are being refused. */
  in_recovery: boolean;
}

/** One line of a log, from siphon-sip's ring or from siphon-pbx's own, with the node that logged it.
 *
 *  `call_id` and `fields` are absent keys rather than nulls when there is nothing for them, and `fields` is
 *  a list of pairs rather than an object so duplicate names survive. `seq` is the line's place in that
 *  node's own log: meaningful only together with `node`. */
export interface LogRecord {
  node: string;
  seq: number;
  timestamp_ms: number;
  level: string;
  target: string;
  message: string;
  call_id?: string;
  fields?: [string, string][];
}

/** A member of the cluster that did not answer, and why. Said to the operator, never left as a gap. */
export interface UnreachableNode {
  node: string;
  reason: string;
}

/** One node's reading of its own log, beside its lines: what the node says about the ring it keeps. */
export interface NodeLogReading<Detail> {
  node: string;
  reading: Reading<Detail>;
}

/** The cluster's log: every node's lines merged by time, oldest first, and what a reader needs to page back
 *  and to follow. The cursors are opaque: hand them back as `before` and `after` unchanged. */
export interface ClusterLog<Detail> {
  records: LogRecord[];
  /** Each node that answered. */
  nodes: NodeLogReading<Detail>[];
  /** Members that did not answer, so their lines are not in `records`. */
  unreachable: UnreachableNode[];
  /** Nodes whose log started over (a restart) since the cursor was handed out. */
  restarted: string[];
  /** Nodes that may have logged more since the cursor than one page holds, so lines are missing. */
  gaps: string[];
  /** The cursor for the page before this one; null when no node has more. */
  older: string | null;
  /** The cursor to follow from; null on a page of older lines. */
  newest: string | null;
}

/** What a node says about its siphon-sip log besides the lines. */
export interface SipLogDetail {
  /** How many records its siphon-sip holds across both rings. */
  retained: number;
  /** The lowest level it kept, in siphon-sip's own upper-case spelling. **Without this an empty page is
   *  unreadable**: it is what tells "no warnings, which is health" from "nothing was kept". */
  retained_level: string;
  streams: number;
}

/** What a node says about its siphon-pbx log besides the lines. */
export interface PbxLogDetail {
  capacity: number;
  /** How many records its ring has dropped to make room since that process started. */
  dropped: number;
}

/** siphon-sip's retained log across the cluster. Not scrollback: bounded rings in each siphon-sip's own
 *  memory, dropping the oldest as new ones arrive and emptied by a restart. */
export interface SipLog extends ClusterLog<SipLogDetail> {
  /** What this log is and is not, carried by the API so no view has to invent a description. */
  note: string;
  /** How many records each siphon-sip is configured to retain across both rings. Not the page size. */
  capacity: number;
}

/** siphon-pbx's own log ring across the cluster. */
export type PbxLog = ClusterLog<PbxLogDetail>;

/** What a log read may be narrowed or positioned by. */
export interface LogQuery {
  level?: string;
  /** Only this node's lines. */
  node?: string;
  /** A page's `older` cursor: the page before it. */
  before?: string;
  /** A page's `newest` cursor, which may be empty: what is new since. */
  after?: string;
}

/** One source siphon-sip is holding banned, and for how much longer. */
export interface Ban {
  ip: string;
  expires_remaining: number;
}

/** The bans siphon-sip holds.
 *
 *  An empty list here does mean the store exists and nothing is banned. siphon-sip answers 404 when the store
 *  is not configured at all, which arrives as the reading being unavailable with that reason rather than as an
 *  empty list — so the two cases never reach this type in the same shape. */
export interface Bans {
  banned: Ban[];
}

/** One registered binding siphon-sip holds: a contact of an address of record. */
export interface Binding {
  aor: string;
  uri: string;
  expires_remaining: number;
  transport: string | null;
  source_addr: string | null;
  /** siphon-sip's own reading: the contact names a different host or port than the REGISTER came from. */
  nated: boolean;
  /** The REGISTER's own Call-ID, which is what the capture files that registration's SIP under. */
  call_id: string | null;
}

/** One rung leg of a live call. `code` is non-null only when `status` is `failed`: it is not a code that is
 *  missing, it is a branch that has not ended. */
export interface Branch {
  target: string | null;
  status: string;
  code: number | null;
  transport: string | null;
  remote_addr: string | null;
  winner: boolean;
}

/** One live call siphon-sip is carrying. `call_id` is the SIP Call-ID, which is what a hangup takes and
 *  what the capture correlates by. */
export interface LiveCall {
  id: string;
  call_id: string;
  state: string;
  a_party: string | null;
  b_party: string | null;
  b_legs: number;
  originated: boolean;
  ringing_secs: number;
  /** Absent until the call is answered, which is why it is not a zero. */
  talk_secs: number | null;
  a_transport: string | null;
  a_remote_addr: string | null;
  branches: Branch[];
}

/** What one of the three actions did. */
export type Done =
  | { outcome: "registration_dropped"; aor: string }
  | { outcome: "unbanned"; ip: string }
  | { outcome: "call_ended"; call_id: string };

/** A row of a cluster-wide reading, and the node that holds it. */
export type Labelled<T> = T & { node: string };

/** A node that contributed nothing to a reading, and why. Shown, never left as a silent gap. */
export interface NodeProblem {
  node: string;
  reason: string;
}

/** A reading across every node. A superset of `Reading`, so `configured` is false only when no node has
 *  siphon-sip's admin API, `unavailable` is set only when no node could be read, and `value` is every
 *  readable node's rows together, each naming its node. `nodes` is every node asked, this one first, and
 *  `unreachable` is each one that contributed nothing (could not be asked, or its siphon-sip could not be
 *  read). */
export interface Clustered<T> extends Reading<Labelled<T>[]> {
  nodes: string[];
  unreachable: NodeProblem[];
}

/** What an action did on one node. */
export type NodeOutcome =
  | "done"
  | "not_found"
  | "gone"
  | "failed"
  | "node_unreachable"
  | "not_configured";

/** One node's part of an action. `message` is absent for a clean `done`. */
export interface NodeResult {
  node: string;
  outcome: NodeOutcome;
  message?: string;
}

/** An action's answer: what was done, and one result per node it was sent to. */
export type ClusterDone = Done & { nodes: NodeResult[] };

/** One trunk's outbound registration at one live node, across every organisation. */
export interface OperatorTrunkRegistration {
  trunk_id: string;
  trunk_name: string;
  tenant_id: string;
  organisation: string;
  /** The node that owns the trunk now, which registers it. Null while nobody does. */
  owner_node: string | null;
  /** The node whose siphon-sip reported this state. */
  node: string;
  state: "registered" | "failed" | "deregistered";
  expires_at: string | null;
  failure_count: number;
  /** The last failure's SIP status, when the state is failed. */
  status_code: number | null;
  /** When the owning siphon-sip last reported: the last refresh the registration saw. */
  updated_at: string;
}

/** One point of a graph. `value` is null where Prometheus reported a gap, which is drawn as a gap and never
 *  as a zero. */
export interface Point {
  at: number;
  value: number | null;
}

/** One series over a window. */
export interface Range {
  series: string;
  unit: string;
  step_secs: number;
  points: Point[];
  truncated: boolean;
}

/** The series the System view may ask for. A fixed list because the API resolves a name to an expression it
 *  holds itself: nothing a request carries reaches Prometheus as PromQL. */
export type SeriesName =
  | "calls_started"
  | "flow_errors"
  | "calls_in_progress"
  | "media_sessions"
  | "sip_requests"
  | "registrations";

export interface Extension {
  number: string;
  name: string;
  /** The mailbox of its own, or null when an administrator took it away. */
  mailbox: string | null;
  /** The user who holds it, or null when nobody does. */
  holder: string | null;
  /** The number a call placed from it shows the called party: one of the organisation's own, or null for the
   *  trunk's own. */
  outbound_caller_id: string | null;
  /** The outbound flow a call placed from it runs, or null for the organisation's own. A flow that refuses what
   *  the extension may not call is how it is kept from calling abroad. */
  outbound_flow_id: string | null;
  /** Whether its phone may register. Off, the phone's REGISTER is refused and it is rung by nobody; the
   *  extension stays a valid target (unavailable) and its password is kept. */
  registration_allowed: boolean;
  /** Do-not-disturb: its phone is not rung, and a call placed to it takes the flow's unavailable port (a direct
   *  dial goes to its mailbox). */
  do_not_disturb: boolean;
  /** Withhold its caller ID by default (originating identification restriction): a call it places is anonymous
   *  to whoever it reaches unless that call asks to present, and an emergency call always presents. */
  withhold_caller_id: boolean;
  /** Reject calls from anonymous callers (anonymous communication rejection): a call placed to this extension
   *  whose caller withheld their identity is refused 433 before its forwards apply. */
  reject_anonymous: boolean;
  /** Where it sends its calls on. */
  forwarding: CallForwarding;
}

/**
 * What an extension forwards. Each target is an extension number of the organisation or a number outside written
 * with a `+` and its country code, or null for no forward.
 */
export interface CallForwarding {
  /** Every call, without ringing the phone. */
  always: string | null;
  /** A call that finds the phone on another call. */
  busy: string | null;
  /** A call the phone rings for `no_answer_seconds` without an answer, or cannot ring at all. */
  no_answer: string | null;
  /** How long the phone rings before the no-answer forward is taken: 5 to 180. */
  no_answer_seconds: number;
}

/** An extension as created. It gets a mailbox of its own unless `voicemail` says otherwise. */
export interface NewExtension {
  number: string;
  name: string;
  voicemail?: boolean;
}

/** An extension's SIP credential, never its password. */
export interface CredentialState {
  number: string;
  /** The SIP domain its digests were made for. */
  realm: string;
  rotated_at: string;
  /** Whether that is still the organisation's SIP domain; if not, the phone needs a new password. */
  current: boolean;
}

/** A password just issued: this is the only time it is shown. */
export interface IssuedCredential {
  username: string;
  realm: string;
  password: string;
}

/** One device credential of an extension, as listed: never its password. */
export interface DeviceCredential {
  id: string;
  /** What the device registers with, `<number>-<suffix>`. */
  username: string;
  label: string | null;
  realm: string;
  issued_at: string;
  /** When siphon-sip stops accepting it; null when it does not expire. */
  expires_at: string | null;
  /** Whether the realm is still the organisation's SIP domain; if not, issue a new one. */
  current: boolean;
}

/** What a new device credential may say: both fields optional, `{}` for neither. */
export interface NewDeviceCredential {
  label?: string;
  /** How long it works, 60 seconds to 365 days; absent, it never expires. */
  ttl_secs?: number;
}

/** A device credential just issued: this is the only time its password is shown. */
export interface IssuedDeviceCredential {
  id: string;
  username: string;
  realm: string;
  password: string;
  expires_at: string | null;
}

/** A provisioning link just issued: it works once, and only until it expires. */
export interface IssuedProvisioningLink {
  /** The URL that returns the phone's configuration. */
  url: string;
  /** The same URL behind the scheme that opens Linphone with it. */
  linphone_url: string;
  expires_at: string;
}

/** One live contact binding of a registered extension. */
export interface RegisteredContact {
  contact: string;
  /** Where the REGISTER came from, as a SIP URI, if known. */
  source: string | null;
  expires_at: string;
  /** The node whose siphon-sip holds the binding. */
  node: string;
  /** The digest username it registered with: the extension's number, or a device credential's username. */
  auth_username?: string | null;
}

/** An extension whose phone is registered right now; absent from the list means offline. */
export interface ExtensionRegistration {
  number: string;
  contacts: RegisteredContact[];
  last_seen: string;
}

export type TrunkDirection = "inbound" | "outbound" | "both";
export type TrunkTransport = "udp" | "tcp" | "tls";
/** By the addresses the trunk sends from, or by a username and password. */
export type TrunkAuthentication = "ip" | "digest";
/** What the carrier recognises a call out by, and so what the `From` user part carries: the number the
 *  flow presents, or the account the trunk authenticates as. */
export type TrunkCarrierIdentification = "number" | "account";
/** Which headers a call diverted out through this trunk carries to say that it was diverted:
 *  History-Info (RFC 7044), Diversion (RFC 5806), both, or neither. */
export type TrunkDiversionHeaders = "both" | "history_info" | "diversion" | "none";
/** What a call out over a trunk offers the carrier for its media: worked out from the signalling
 *  transport ("auto": SRTP over TLS, plain RTP over UDP or TCP), or named outright. TLS is hop-by-hop
 *  and mandates nothing about the media, so a carrier that signals over TLS and takes plain RTP is a
 *  real thing and "plain" is how it stays reachable. */
export type TrunkMedia = "auto" | "plain" | "srtp";

/** A trunk as created or changed. */
export interface TrunkSettings {
  name: string;
  direction: TrunkDirection;
  /** A DNS name or an IP address, without the port. */
  host: string;
  /** 5060, or 5061 over TLS, when null. */
  port: number | null;
  transport: TrunkTransport;
  authentication: TrunkAuthentication;
  /** "number" (today's behaviour) unless the carrier recognises us by the trunk's account instead.
   *  Only a trunk with digest authentication has an account, so "account" needs one. */
  carrier_identifies_us_by: TrunkCarrierIdentification;
  /** "both" unless the carrier refuses one of the two, or a forwarded call altogether. */
  diversion_headers: TrunkDiversionHeaders;
  /** "auto" unless this carrier wants the opposite of what its signalling transport suggests. */
  media: TrunkMedia;
  username: string | null;
  /** Write-only. On a change, null keeps the stored password; authentication by address clears it. */
  password: string | null;
  realm: string | null;
  registers: boolean;
  /** 3600 when null. */
  registration_interval_secs: number | null;
  /** In CIDR form, or single addresses. */
  source_networks: string[];
  /** The node a registering trunk is registered from whenever that node runs; any node when null. */
  preferred_node: string | null;
  /** Whether calls out leave from the node that registers it. Only a registering trunk may; true for a
   *  registering trunk and false for any other when left out. */
  outbound_via_owner?: boolean;
  /** Whether numbers shaped like extensions that no extension here answers go out over this trunk, for
   *  linking to another phone system. Not on a trunk that only takes calls; false when left out. */
  carries_extensions?: boolean;
  /** An outbound proxy: a SIP URI such as `sip:sbc.example.com:5060;transport=udp` (`sips:` is TLS) that every
   *  request of the trunk is sent to, while `host` stays the registrar and address-of-record domain. Its host is
   *  found by A/AAAA, never SRV, so a URI with no port is sent to 5060 (5061 over TLS). Null, empty or left out:
   *  requests go to the host. */
  proxy?: string | null;
  /** The registration number: the user part of the address of record the trunk registers under
   *  (`sip:<number>@<host>`), for a carrier that wants a phone number there while `username` is used only in the
   *  Digest `Authorization`. A SIP user part of at most 64 characters, such as `+15550123`. Null, empty or left
   *  out: the username is the user part. Digest trunks only. */
  registration_user?: string | null;
  /** The most calls, in and out together, the trunk carries at once: a call in past it is refused 503 and a call
   *  out skips the trunk. 1 to 100000; null or left out is no limit. */
  max_concurrent_calls?: number | null;
  /** The most new calls, in and out together, the trunk takes in any one second. 1 to 100000; null or left out
   *  is no limit. */
  max_calls_per_second?: number | null;
}

/** A trunk as read back: whether it has a password, never the password. */
export interface Trunk {
  id: string;
  name: string;
  direction: TrunkDirection;
  host: string;
  /** Null: found by DNS (SRV, then the transport's default port). */
  port: number | null;
  transport: TrunkTransport;
  authentication: TrunkAuthentication;
  carrier_identifies_us_by: TrunkCarrierIdentification;
  diversion_headers: TrunkDiversionHeaders;
  media: TrunkMedia;
  username: string | null;
  has_password: boolean;
  realm: string | null;
  registers: boolean;
  registration_interval_secs: number;
  /** The user part of the Contact siphon-pbx registers. */
  contact_user: string;
  /** IPv4 before IPv6, each with its prefix. */
  source_networks: string[];
  created_at: string;
  updated_at: string;
  /** The node that registers it, once one has taken it. Only a trunk that registers has one. */
  owner_node: string | null;
  /** The node taking it over from its owner, while a handoff is under way. */
  handoff_node: string | null;
  /** The node it is pinned to. */
  preferred_node: string | null;
  /** Whether calls out leave from the node that registers it, for a carrier that accepts a call only from
   *  the address that registered. */
  outbound_via_owner: boolean;
  /** Whether numbers shaped like extensions that no extension here answers go out over this trunk. */
  carries_extensions: boolean;
  /** The number a call out shows when a flow's caller ID is "the trunk's own number": one of the numbers
   *  assigned to it. Null leaves the number to the carrier. */
  presented_number: string | null;
  /** The outbound proxy the trunk's requests are sent to, as the server normalised it; null sends them to the
   *  host. */
  proxy: string | null;
  /** The registration number the trunk registers under instead of its username; null registers under the
   *  username. */
  registration_user: string | null;
  /** The most calls the trunk carries at once; null is no limit. */
  max_concurrent_calls: number | null;
  /** The most new calls the trunk takes in a second; null is no limit. */
  max_calls_per_second: number | null;
  /** The calls the trunk carries now, across every node, as its limits count them; null for a trunk with no
   *  limit, which counts nothing. Read only. */
  calls_up: number | null;
}

/** A number the organisation owns, or a block of consecutive numbers (`from` and `to` are the same for a single
 *  number), as `GET /trunks/numbers` lists it. Written with a leading `+`. */
export interface OrganisationNumber {
  id: string;
  from: string;
  to: string;
  label: string | null;
  /** The trunk it is assigned to, or null while it has none. */
  trunk: string | null;
  created_at: string;
}

/** A number or block to add. `to` is left out for a single number. */
export interface NumberEntry {
  from: string;
  to?: string | null;
  label?: string | null;
  trunk?: string | null;
}

/** A number as `/directory` offers it to a picker: the numbers and nothing else. */
export interface NumberChoice {
  from: string;
  to: string;
}

export type TrunkRegistrationState = "registered" | "failed" | "deregistered";

/** A registering trunk's outbound-registration state, as one node's siphon-sip last reported it. */
export interface TrunkRegistration {
  trunk_id: string;
  /** The node whose siphon-sip reported it. One node registers a trunk at a time (its owner), so a trunk
   *  has one of these, or two for the moment it moves from one node to another. */
  node: string;
  state: TrunkRegistrationState;
  /** When it lapses unless refreshed, while registered. */
  expires_at: string | null;
  failure_count: number;
  /** The last failure's SIP status, when failed. */
  status_code: number | null;
  updated_at: string;
}

export type TrunkHealthState = "healthy" | "checking" | "down" | "no_address" | "not_served";

/** One trunk's health as this node's siphon-sip sees it from its OPTIONS probes. The counts are null when
 *  siphon-sip reported no group for the trunk, which is not the same as a group reporting zero. */
export interface TrunkHealth {
  trunk_id: string;
  state: TrunkHealthState;
  up: number | null;
  total: number | null;
  checks_missed: number | null;
  failure_threshold: number | null;
}

/** What an API token may do. */
export type ApiTokenScope =
  | "flows:read"
  | "calls:originate"
  | "recordings:read"
  | "calls:web"
  | "calls:translate"
  | "cdrs:read"
  | "prompts:read"
  | "prompts:write"
  | "transfers:read"
  | "transfers:write"
  | "queues:read"
  | "calls:live"
  | "queues:agents"
  | "calls:events"
  | "calls:history";

/** An API token as the list shows it: never the token itself. */
export interface ApiToken {
  id: string;
  name: string;
  /** The token's last four characters, to tell tokens apart. */
  hint: string;
  scopes: ApiTokenScope[];
  /** Who issued it, if their account still exists. */
  created_by: string | null;
  created_at: string;
  expires_at: string;
  last_used_at: string | null;
}

/** A token to issue. */
export interface NewApiToken {
  name: string;
  scopes: ApiTokenScope[];
  /** Days until it expires; the server takes 1 to 365, and 90 when this is left out. */
  expires_in_days?: number;
}

/** A token just issued: this is the only time the token itself is shown. */
export interface IssuedApiToken extends ApiToken {
  token: string;
}

/** What an operator token may do at the operator address. */
export type OperatorTokenScope =
  | "organisations:read"
  | "organisations:write"
  | "voice-bot:write"
  | "organisations:bots"
  | "trunks:read"
  | "trunks:write"
  | "trunks:secrets"
  | "extensions:read"
  | "extensions:write"
  | "extensions:credentials"
  | "numbers:read"
  | "numbers:write"
  | "flows:write"
  | "calls:web"
  | "calls:originate"
  | "cdrs:read"
  | "prompts:read"
  | "prompts:write"
  | "queues:read"
  | "queues:agents"
  | "calls:history";

/** An operator token as the list shows it: never the token itself. It acts as the operator who issued it. */
export interface OperatorToken {
  id: string;
  name: string;
  /** The token's last four characters, to tell tokens apart. */
  hint: string;
  scopes: OperatorTokenScope[];
  operator_id: string;
  /** The operator who issued it, whom it acts as. */
  created_by: string;
  created_at: string;
  expires_at: string;
  last_used_at: string | null;
  /** When it was revoked; a revoked token stays listed. */
  revoked_at: string | null;
}

/** An operator token to issue. */
export interface NewOperatorToken {
  name: string;
  scopes: OperatorTokenScope[];
  /** Days until it expires; the server takes 1 to 365, and 90 when this is left out. */
  expires_in_days?: number;
}

/** An operator token just issued: this is the only time the token itself is shown. */
export interface IssuedOperatorToken extends OperatorToken {
  token: string;
}

export interface Prompt {
  id: string;
  name: string;
  duration_ms: number;
  sample_rate: number;
  channels: number;
  size_bytes: number;
  created_at: string;
}

/** Which provider interface an endpoint speaks. It is the dialect, not the company: an endpoint on your
 *  own hardware that serves the same route is reached with the same kind and a base URL of its own. */
export type AiProviderKind = "cartesia" | "deepgram" | "openai-compatible" | "anthropic";

/** What a provider is set up to do. A provider is a kind *and* a capability: the pair decides which
 *  path a call goes to and, the part that matters to whoever agrees to it, what leaves the machine. */
export type AiCapability = "text-to-speech" | "speech-to-text" | "language-model" | "flow-copilot";

/** One capability of one kind: where a call goes, and what it takes with it. Both come from the
 *  server, so no claim about what is sent is written out a second time in the browser. */
export interface AiCapabilityDescription {
  capability: AiCapability;
  /** The path a call for this capability appends to the base URL. */
  path: string;
  /** What leaves this machine, in a sentence to print as it stands. */
  sends: string;
  /** Whether that came off a call rather than out of the console. */
  sends_call_content: boolean;
}

/** Where an endpoint runs, as the administrator declares it. */
export type AiProviderHosting = "cloud" | "local";

/** One kind as this build can speak to it: everything the form for it needs, so no request's shape is
 *  written out a second time in the browser. */
export interface AiProviderKindDescription {
  kind: AiProviderKind;
  default_base_url: string;
  /** What this kind serves, each with its path and its disclosure. */
  capabilities: AiCapabilityDescription[];
  /** Whether a voice on this kind carries a voice identifier beside its model. */
  needs_a_voice_identifier: boolean;
}

/** A provider as created or changed. */
export interface AiProviderSettings {
  name: string;
  kind: AiProviderKind;
  hosting: AiProviderHosting;
  /** The prefix each call's path is appended to. */
  base_url: string;
  /** Write-only. On a change, null keeps the stored key. */
  api_key: string | null;
}

/** A provider as read back: whether it has a key, never the key. */
export interface AiProvider {
  id: string;
  name: string;
  kind: AiProviderKind;
  hosting: AiProviderHosting;
  base_url: string;
  /** The host of `base_url`: where text goes, as a fact rather than a setting. */
  endpoint_host: string;
  has_api_key: boolean;
  /** How many of the organisation's voices are set up on it. */
  voices: number;
  /** How many of the organisation's recognisers and language models are set up on it. */
  models: number;
  /** What this provider's kind serves, and what a call to it sends off the machine. */
  capabilities: AiCapabilityDescription[];
  created_at: string;
  updated_at: string;
}

/** A voice as created or changed. */
export interface AiVoiceSettings {
  name: string;
  provider_id: string;
  /** The provider's own model identifier. */
  model: string;
  /** The provider's own voice identifier, for a kind whose model does not name the voice. */
  voice: string | null;
}

/** A voice as read back, with the provider it is on. */
export interface AiVoice {
  id: string;
  name: string;
  provider_id: string;
  provider_name: string;
  provider_kind: AiProviderKind;
  provider_hosting: AiProviderHosting;
  /** Where speaking with this voice sends the text. */
  endpoint_host: string;
  model: string;
  voice: string | null;
  created_at: string;
  updated_at: string;
}

/** A recogniser or a language model as created or changed. */
export interface AiModelSettings {
  name: string;
  capability: AiCapability;
  provider_id: string;
  /** The provider's own model identifier. */
  model: string;
  /** The language a recogniser should expect, as the provider spells it. Null lets it decide. */
  language: string | null;
}

/** A recogniser or a language model as read back, with the provider it is on. */
export interface AiModel {
  id: string;
  name: string;
  capability: AiCapability;
  provider_id: string;
  provider_name: string;
  provider_kind: AiProviderKind;
  provider_hosting: AiProviderHosting;
  /** Where using this model sends what `sends` describes. */
  endpoint_host: string;
  /** The whole URL a call with it goes to, so the console never rebuilds it. */
  endpoint_url: string;
  /** What leaves this machine when it is used, in a sentence to print as it stands. */
  sends: string;
  model: string;
  language: string | null;
  created_at: string;
  updated_at: string;
}

/** Which party said something: the channel of the tee the audio came in on, never a guess. */
export type TranscriptSpeaker = "caller" | "callee";

/** One stretch of speech by one party, on the call's own clock. */
export interface TranscriptSegment {
  speaker: TranscriptSpeaker;
  /** Milliseconds from the moment the transcription started, which is when the flow's step ran. */
  start_ms: number;
  end_ms: number;
  text: string;
}

/** A call's transcript, and its summary where the flow's step asked for one. */
export interface CallTranscript {
  call_id: string;
  segments: TranscriptSegment[];
  language: string | null;
  summary: string | null;
  /** Whether anything was dropped for being over a ceiling. Shown, so a prefix never reads as the whole. */
  truncated: boolean;
  created_at: string;
}

/** Text to speak with one of the organisation's voices. */
export interface PromptFromText {
  voice_id: string;
  text: string;
}

/**
 * One of the organisation's voice bots. Its secret is write-only, so this says only whether it has one.
 *
 * A bot has a `name` of its own because a flow's voice block picks one out, and it is picked out by `id`
 * and never by name: renaming a bot leaves every published flow that names it running unchanged.
 *
 * `endpoint_host` and `is_protected` are facts the server reads off the address rather than settings: the
 * host is where a caller's voice goes, and protected means TLS or loopback — the two shapes an
 * unprotected address is refused in favour of.
 */
export interface VoiceBot {
  id: string;
  /** What an author picks it out by. Unique within the organisation, and never what a flow stores. */
  name: string;
  /** How this bot is reached. Neither kind is the real one and a flow cannot tell them apart. */
  kind: VoiceBotKind;
  /** Absent for a bot this PBX runs, whose address is the deployment's own rather than anybody's setting. */
  endpoint?: string;
  endpoint_host?: string;
  is_protected: boolean;
  has_secret: boolean;
  /** What does the three jobs of a conversation, for a bot this PBX runs. Empty for one somebody else
   *  runs, which runs its own and is told nothing about this organisation's. */
  roles: VoiceBotRole[];
  /** How much of each call its brief carries. */
  context: VoiceBotContext;
  /** What that setting sends, in the server's own words. */
  context_sends: string;
  /** How the media engine treats the bot's audio. */
  media: VoiceBotMedia;
  /** What that setting does, in the server's own words. */
  media_describes: string;
  /** The audio settings the bot changes from its `media` preset, by the engine's own names. `{}` when it
   *  changes none. */
  audio: VoiceBotAudio;
  /** Where the call's brief is sent while the caller is still ringing. Absent when it is told nothing
   *  before the call is answered, and always for a bot this PBX runs. */
  prepare_url?: string;
  /** The DNS suffix under which the bot may name the instance that takes the media connection. Absent when
   *  it may not, and always for a bot this PBX runs. */
  instance_domain?: string;
  /** The networks (CIDRs) inside which the bot may name that instance by IP address. Absent when it may
   *  not, and always for a bot this PBX runs. */
  instance_network?: string[];
  created_at: string;
  updated_at: string;
}

/** How much of each call a voice bot's brief carries: nothing about whose call it is, which organisation's,
 *  or also who called which number over which trunk. A caller who withheld their identity stays withheld. */
export type VoiceBotContext = "none" | "organisation" | "full";

/** One setting and what a bot set to it is told, as the server says it. The console prints `sends` as it
 *  stands and writes no such sentence of its own. */
export interface VoiceBotContextDescription {
  context: VoiceBotContext;
  sends: string;
}

/** Who owns turn taking on a bot's call: the media engine (noise suppression, echo cancellation, speech
 *  events and barge-in), the bot (echo cancellation only), or nobody (the audio as it arrived). The wire is
 *  16 kHz in all three. */
export type VoiceBotMedia = "engine_turns" | "bot_turns" | "raw";

/** One media setting and what it does, as the server says it. */
export interface VoiceBotMediaDescription {
  media: VoiceBotMedia;
  describes: string;
}

/** One of the media engine's audio settings a bot may change from its `media` preset, by the engine's name. */
export type AudioSettingName =
  | "echo_cancellation"
  | "echo_delay_search_ms"
  | "echo_long_tail"
  | "echo_residual_suppression"
  | "noise_suppression"
  | "ws_vad"
  | "ws_vad_engine"
  | "ws_vad_min_speech_ms"
  | "ws_vad_threshold"
  | "ws_vad_hangover_ms"
  | "ws_barge_in"
  | "ws_sample_rate";

/** A setting's value: a switch, a number, or one of a choice's words. */
export type AudioValue = boolean | number | string;

/** The settings a bot changes from its preset. A setting left out is the preset's. */
export type VoiceBotAudio = Partial<Record<AudioSettingName, AudioValue>>;

/** What a setting does nothing without, so the console disables it while that is off. */
export type AudioRequirement = "echo_cancellation" | "speech_detection" | "energy_detector";

/** One audio setting as the server describes it (`/voice-bot-audio`): what it takes, what it does, and what
 *  each preset runs it at. */
export interface AudioSettingDescription {
  setting: AudioSettingName;
  group: "echo" | "noise" | "speech_detection" | "wire";
  kind: "switch" | "number" | "choice";
  minimum?: number;
  maximum?: number;
  /** What a number must be a multiple of. */
  step?: number;
  /** The words a choice takes. */
  choices?: string[];
  unit?: string;
  requires?: AudioRequirement;
  /** What it takes, in words. */
  allowed: string;
  /** What the engine does when nothing names it; null for the wire rate, which is then the call's own. */
  engine_default: AudioValue | null;
  presets: Record<VoiceBotMedia, AudioValue | null>;
  /** One line of help, in the server's own words. */
  describes: string;
}

/** How a voice bot is reached: at an endpoint somebody else serves, or by this deployment itself. */
export type VoiceBotKind = "endpoint" | "hosted";

/** One of the three jobs a spoken conversation needs. */
export type VoiceBotRoleName = "speech_to_text" | "language_model" | "text_to_speech";

/** One role of a bot this PBX runs, as the server describes it. `sends` comes from the server, so no claim
 *  about what leaves the machine is written out a second time in the browser. */
export interface VoiceBotRole {
  role: VoiceBotRoleName;
  /** The organisation's own name for the model or voice, or the identifier a local model is loaded with. */
  name: string;
  /** Whether this role runs inside the voice runtime rather than at a provider. */
  is_local: boolean;
  provider_name?: string;
  /** The host a call for this role reaches. Absent for a local model, which reaches nothing. */
  endpoint_host?: string;
  /** What this role sends off the machine, in a sentence to print as it stands. */
  sends: string;
}

/** One job of a bot this PBX runs, as the console offers it. */
export interface VoiceBotRoleDescription {
  role: VoiceBotRoleName;
  /** What a call sends to the provider serving this role. */
  sends: string;
  /** What it sends when the runtime loads the model itself, which is nothing. */
  sends_when_local: string;
  /** Whether the runtime can do this job with a model of its own at all. */
  can_be_local: boolean;
}

/** Whether this deployment runs voice bots of its own, and what each job of one would send. */
export interface VoiceRuntimeHosting {
  /** False where the voice overlay is not deployed: a bot then has to be one somebody else runs. */
  runs_bots: boolean;
  /**
   * Whether the operator named private networks a bot may be reached on over plain ws://, at an IP address
   * written out inside one. Which networks is not said; the server refuses an address outside them.
   */
  plain_ws_on_private_networks: boolean;
  roles: VoiceBotRoleDescription[];
}

/** A bot as created or changed.
 *
 * One shape for both kinds, as the server takes it: a body naming no `kind` is a bot somebody else runs,
 * which is what every bot was. The fields that do not apply to the kind are refused rather than ignored. */
export interface VoiceBotSettings {
  name: string;
  kind: VoiceBotKind;
  /** For a bot somebody else runs. Null on one this PBX runs. */
  endpoint: string | null;
  /** Write-only, and null on a bot this PBX runs: it reads a brief as the deployment's own runtime. */
  secret: string | null;
  /** For a bot this PBX runs: which of the organisation's models and voices do each job. */
  language_model: string | null;
  speech_to_text: string | null;
  local_speech_to_text: string | null;
  voice: string | null;
  local_voice: string | null;
  /** Left out keeps the stored setting; `none` for a new bot. */
  context?: VoiceBotContext;
  /** Left out keeps the stored setting; `engine_turns` for a new bot. */
  media?: VoiceBotMedia;
  /** Replaces the stored settings as a whole: left out keeps them, `{}` clears them. */
  audio?: VoiceBotAudio;
  /** Where the call's brief is sent while the caller is still ringing. Left out keeps the stored address and
   *  an empty string clears it. Refused on a bot this PBX runs. */
  prepare_url?: string;
  /** The DNS suffix under which the bot may name the instance that takes the media connection. Left out keeps
   *  the stored one and an empty string clears it. Refused on a bot this PBX runs. */
  instance_domain?: string;
  /** One to eight CIDRs, each inside a private network the deployment names. Left out keeps the stored list
   *  and `[]` clears it. Refused on a bot this PBX runs. */
  instance_network?: string[];
}

/**
 * One of an organisation's announcement endpoints: where a remote announcement block asks for the audio to
 * play, once per call, with a POST that carries the call's context.
 *
 * A block picks one out by `id`, so renaming it changes no flow. Every request is signed with the
 * endpoint's signing secret, which is shown once, when it is made: only `has_signing_secret` comes back. An
 * endpoint that predates signing has none and is not asked until one is made for it. `context` is the same setting a voice bot has, and `context_sends` is the
 * server's sentence for it.
 */
export interface AnnouncementEndpoint {
  id: string;
  name: string;
  url: string;
  has_signing_secret: boolean;
  context: VoiceBotContext;
  context_sends: string;
  created_at: string;
  updated_at: string;
}

/** An endpoint as created or changed. The signing secret is not a setting: the server makes it. */
export interface AnnouncementEndpointSettings {
  name: string;
  url: string;
  /** Left out keeps the stored setting; `full` for a new endpoint. */
  context?: VoiceBotContext;
}

/** The answer to creating an endpoint or rotating its secret: the endpoint, and the signing secret **once**.
 *  It is never in any other answer. */
export type AnnouncementEndpointWithSecret = AnnouncementEndpoint & { signing_secret: string };

/** What a test of an endpoint found. `ok` is whether it answered 200 with audio the PBX can play. */
export interface AnnouncementEndpointTest {
  ok: boolean;
  status_code?: number;
  duration_ms?: number;
  sample_rate?: number;
  channels?: number;
  /** Why it was not ok. Names the host at most, never the signing secret or the whole URL. */
  error?: string;
}

/** The announcement endpoint the deployment provides, as the operator reads it back: that it has a signing
 *  secret, never the secret. Every organisation's remote announcement block may name it by `id`. */
export interface DeploymentAnnouncementEndpoint {
  id: string;
  name: string;
  url: string;
  /** Where every organisation's calls ask for their audio, read off the address. */
  host: string;
  /** Always true: one is required to store it. */
  has_signing_secret: boolean;
  context: VoiceBotContext;
  /** What that setting sends, in the server's own words. */
  context_sends: string;
  /** False: organisations cannot add endpoints of their own, and removing this one is refused. */
  organisations_may_add_endpoints: boolean;
  created_at: string;
  updated_at: string;
}

/** The deployment endpoint as the operator sets it. `signing_secret` is write-only: left out or blank, the
 *  server makes one the first time and keeps the stored one after. */
export interface DeploymentAnnouncementEndpointSettings {
  name: string;
  url: string;
  signing_secret?: string | null;
  /** Left out keeps the stored setting; `full` the first time. */
  context?: VoiceBotContext;
  /** Left out keeps the stored value; true the first time. */
  organisations_may_add_endpoints?: boolean;
}

/** A write's answer: the endpoint, and the signing secret **once**, when this write (or a rotation) made it.
 *  Null when it kept the stored one or used the one the operator supplied. */
export type DeploymentAnnouncementEndpointWritten = DeploymentAnnouncementEndpoint & {
  signing_secret: string | null;
};

/** The deployment endpoint as an organisation sees it: the id a block names, its name, and whether the
 *  organisation may add endpoints of its own. Where it is and how it is signed are the operator's. */
export interface ProvidedAnnouncementEndpoint {
  id: string;
  name: string;
  organisations_may_add_endpoints: boolean;
}

/**
 * The voice bot the deployment's operator provides, as an organisation sees it: its name, and whether the
 * organisation may use bots of its own beside it.
 *
 * Not one of the organisation's bots: it cannot be changed, removed or named in a flow. A voice block that
 * names no bot reaches it while the organisation has no bot of its own. Where it is and whether it has a
 * secret are the operator's business, so they are not here.
 */
export interface ProvidedVoiceBot {
  name: string;
  /** False: this is the only bot the organisation uses. Every voice block reaches it, whatever bot it names,
   *  and adding a bot is refused (`organisation_bots_not_allowed`). */
  organisations_may_add_bots: boolean;
}

/** The one recording notice the operator uploads: copied into each new organisation's prompts when
 *  `record_new_organisations` is on. */
export interface RecordingNotice {
  duration_ms: number;
  sample_rate: number;
  channels: number;
  /** As stored: 16-bit PCM whatever it was uploaded as. */
  size_bytes: number;
  updated_at: string;
}

/** The voice bot the deployment provides, as the operator reads it back: whether it has a secret, never
 *  the secret. Reached at an endpoint only: a bot this PBX runs names one organisation's own providers. */
export interface DeploymentVoiceBot {
  id: string;
  name: string;
  endpoint: string;
  /** Where every organisation's callers' voices go, read off the address. */
  endpoint_host: string;
  has_secret: boolean;
  /** Whether an organisation created from now on starts with an inbound flow handing every call to this
   *  bot. Organisations that already exist are never touched by it. */
  default_flow_for_new_organisations: boolean;
  /** Whether the flow a new organisation starts with plays the recording notice and records the call before
   *  the bot takes it. Only has an effect while the new-organisation flow is on, and can only be on while a
   *  notice is uploaded. */
  record_new_organisations: boolean;
  /** The uploaded notice, without its audio. Absent while none is uploaded. */
  recording_notice?: RecordingNotice;
  /** Whether organisations may use voice bots of their own. False makes this the only bot any organisation
   *  uses, and removing it is refused until it is true again. */
  organisations_may_add_bots: boolean;
  /** How much of each call its brief carries: the calling organisation's details on each call. */
  context: VoiceBotContext;
  /** What that setting sends, in the server's own words. */
  context_sends: string;
  /** How the media engine treats the bot's audio. */
  media: VoiceBotMedia;
  /** What that setting does, in the server's own words. */
  media_describes: string;
  /** The audio settings the bot changes from its `media` preset, by the engine's own names. `{}` when it
   *  changes none. */
  audio: VoiceBotAudio;
  /** Where the call's brief is sent while the caller is still ringing. Absent when it is told nothing. */
  prepare_url?: string;
  /** The DNS suffix under which the bot may name the instance that takes the media connection. */
  instance_domain?: string;
  /** The networks (CIDRs) inside which the bot may name that instance by IP address. */
  instance_network?: string[];
  created_at: string;
  updated_at: string;
}

/** What the operator's request to bring organisations up to the current default flow did, or with a dry run
 *  would do, for one organisation. */
export type DefaultFlowStatus = "updated" | "would_update" | "up_to_date" | "edited" | "no_provenance" | "refused";

export interface OrganisationDefaultFlow {
  organisation: string;
  name: string;
  /** The default flow considered. Null for `no_provenance`. */
  flow: string | null;
  status: DefaultFlowStatus;
  /** Why it was not updated, for `edited`, `no_provenance` and `refused`. */
  reason: string | null;
  /** The version published, for `updated`. */
  published_version: number | null;
}

export interface DefaultFlowUpdate {
  /** Nothing was written. */
  dry_run: boolean;
  /** The default the organisations were compared with: plain or recording, and its document's revision. */
  version: string;
  organisations: OrganisationDefaultFlow[];
}

/** The flow a default flow is made from: a snapshot of an organisation's live flow, with where it came from. */
export interface DefaultFlowTemplate {
  source_organisation_id: string;
  source_flow_id: string;
  /** The version of the source flow that was live when the template was taken. */
  source_version: number;
  /** The SHA-256, in hex, of the document as the database holds it. */
  sha256: string;
  /** What a default flow made from it records as its version: `template/<sha256>`. */
  version: string;
  set_at: string;
  /** The operator who chose it, by name as they were then. */
  set_by: string;
  document: Flow;
}

/** One reason a flow cannot be the template, from a 422 `template_refused`. */
export interface TemplateRefusal {
  code: TemplateRefusalCode;
  message: string;
  /** The block it is about, when it is about one. */
  node?: string;
}

export type TemplateRefusalCode =
  | "no_entry"
  | "several_entries"
  | "outbound_entry"
  | "not_catch_all"
  | "numbers_claimed"
  | "foreign_announcement_endpoint"
  | "foreign_prompt"
  | "bot_named"
  | "names_extension"
  | "names_mailbox"
  | "names_schedule"
  | "names_toggle"
  | "names_queue"
  | "names_trunk"
  | "names_flow"
  | "names_transfer_destination"
  | "names_organisation"
  | "does_not_validate";

/** The flow that answers an organisation's catch-all, as the operator's claims read names it. */
export interface ClaimedBy {
  flow_id: string;
  flow_name: string;
}

/** What an organisation's live flows claim; the operator reads it to find the flow that takes every other number. */
export interface OrganisationClaims {
  numbers: (ClaimedBy & { number: string })[];
  ranges: (ClaimedBy & { from: string; to: string })[];
  catch_all: ClaimedBy | null;
}

/** What replacing an organisation's default flow with the template did. */
export interface ReplacedDefaultFlow {
  flow: string;
  /** The organisation had no flow holding its catch-all, so one was made (201) rather than versioned (200). */
  created: boolean;
  /** The version live before, when the flow already existed. */
  previous_version: number | null;
  published_version: number;
  /** What the default is recorded as: `template/<sha256>`. */
  version: string;
}

/** The voice bot the deployment provides, as the operator sets it. `secret` is write-only: required the
 *  first time, and null (or empty) on a change keeps the stored one. `default_flow_for_new_organisations`
 *  left out keeps the stored value. */
export interface DeploymentVoiceBotSettings {
  name: string;
  endpoint: string;
  secret: string | null;
  default_flow_for_new_organisations?: boolean;
  /** Left out keeps the stored value. Refused (422, `recording_notice_missing`) while no notice is uploaded. */
  record_new_organisations?: boolean;
  /** Left out keeps the stored setting; `none` the first time. */
  context?: VoiceBotContext;
  /** Left out keeps the stored value; true the first time. */
  organisations_may_add_bots?: boolean;
  /** Left out keeps the stored setting; `engine_turns` the first time. */
  media?: VoiceBotMedia;
  /** Replaces the stored settings as a whole: left out keeps them, `{}` clears them. */
  audio?: VoiceBotAudio;
  /** Left out keeps the stored address; an empty string clears it. */
  prepare_url?: string;
  /** Left out keeps the stored domain; an empty string clears it. */
  instance_domain?: string;
  /** Left out keeps the stored list; `[]` clears it. */
  instance_network?: string[];
}

/** The organisation's transcriber as it is read back: whether it has a secret, never the secret.
 *
 * One per organisation and no name, because a flow's Transcribe step names none: which recogniser does the
 * work is the organisation's setting rather than the flow's, so a published flow version holds no id to go
 * stale when it is changed. A voice bot is named for the opposite reason — what a flow chooses there is
 * which bot takes the call. */
export interface Transcriber {
  /** How it is reached. Neither kind is the real one, and a flow's Transcribe step cannot tell them
   *  apart — it names no transcriber at all. */
  kind: TranscriberKind;
  /** Absent for one this deployment runs, whose address is the deployment's own setting. */
  endpoint?: string | null;
  /** The host on its own: where a caller's voice goes, said as a fact rather than as a setting. Absent
   *  for one this deployment runs, for the same reason as `endpoint`. */
  host?: string | null;
  /** Whether a caller's audio may cross this address: over TLS, or to a loopback address written out.
   *  Always true for one this deployment runs, whose runtime address is held to the same rule at
   *  start-up. */
  protected: boolean;
  /** Without one, nothing can tell this transcriber's posts from a stranger's, and a posted transcript is
   *  refused. Always false for one this deployment runs, which has nothing of its own to prove: it
   *  authenticates as the deployment's own runtime. */
  has_secret: boolean;
  /** What does the jobs of a transcription, for one this deployment runs, and what each one sends. Empty
   *  for one somebody else runs, which runs its own and is told nothing about ours. */
  roles: TranscriberRole[];
  created_at: string;
  updated_at: string;
}

/** Whether the transcriber is a WebSocket somebody else serves, or one this deployment runs itself. */
export type TranscriberKind = "endpoint" | "hosted";

/** Which job of a transcription something is named for. */
export type TranscriberRoleName = "speech_to_text" | "language_model";

/** One job of a transcriber this deployment runs, as it is read back. */
export interface TranscriberRole {
  role: TranscriberRoleName;
  /** Which model row this is, where it is one of the organisation's. Absent for a local model, which is a
   *  row in no table. Carried so this page can pre-select the picker it is editing. */
  id?: string | null;
  /** The organisation's own name for the model, or the identifier a local model is loaded with. */
  name: string;
  /** Whether this job runs inside the deployment's runtime rather than at a provider. */
  is_local: boolean;
  provider_name?: string | null;
  /** The host a call for this job reaches. Absent for a local model, which reaches nothing. */
  endpoint_host?: string | null;
  /** What this job sends, in a sentence this page prints as it stands. */
  sends: string;
}

/** One kind of transcriber, and what a transcribed call sends to one.
 *
 * Both kinds are served whether or not one is configured, because the console shows them while an
 * administrator is *choosing* a kind: what the choice is between is where their callers' voices go. */
export interface TranscriberKindDescription {
  kind: TranscriberKind;
  sends: string;
  summary_sends: string;
  /** Whether a transcriber of this kind can be configured here at all. False for `hosted` without the
   *  voice runtime. */
  available: boolean;
}

/** One job a transcriber this deployment runs names something for, as the console offers it. */
export interface TranscriberRoleDescription {
  role: TranscriberRoleName;
  sends: string;
  sends_when_local: string;
  can_be_local: boolean;
  required: boolean;
  /** Which provider kinds can do this job, so the picker offers exactly what a save would accept. */
  provider_kinds: AiProviderKind[];
}

/** The transcriber, and what a transcribed call sends to one of either kind.
 *
 * **The sentences come from the server, deliberately, and this page prints them as they stand.** They
 * describe what the code actually sends; a copy written in the browser is a copy that drifts from it — and
 * the two kinds send a call's audio to materially different places, so one wording covering both would be
 * the misleading kind. */
export interface TranscriberSettingsRead {
  /** Absent where the organisation has configured none, which is the ordinary state. */
  transcriber?: Transcriber | null;
  /** Whether this deployment can run transcription itself, which is the same runtime that runs a hosted
   *  voice bot and the same configuration. */
  runs_transcription: boolean;
  kinds: TranscriberKindDescription[];
  roles: TranscriberRoleDescription[];
}

/** The transcriber as it is set. Sent without a secret, or with an empty one, it keeps the stored one. */
export interface TranscriberSettings {
  /** Absent means `endpoint`, which is what every transcriber was. */
  kind?: TranscriberKind | null;
  /** Where one somebody else runs is. Refused on one this deployment runs. */
  endpoint?: string | null;
  /** Refused on one this deployment runs, which authenticates as the deployment's own runtime. */
  secret?: string | null;
  /** Which of the organisation's recognisers hears the call, or a local model instead. Exactly one, on
   *  one this deployment runs. */
  speech_to_text?: string | null;
  local_speech_to_text?: string | null;
  /** Which language model writes a summary. Optional: name none and nothing is ever sent to one. */
  language_model?: string | null;
}

/** The organisation's own translator: a WebSocket service the media engine will dial with both parties of a
 *  connected call. **Nothing translates a call yet**; this is the configuration a later flow step reads. */
export interface Translator {
  endpoint: string;
  /** The host on its own: where both parties' voices will go. */
  host: string;
  /** Whether the voices may cross this address: over TLS, or to a loopback address written out. */
  protected: boolean;
  /** Whether a secret is stored. It cannot be read back. */
  has_secret: boolean;
  /** Hertz: one of `TranslatorSettingsRead.sample_rates`. */
  sample_rate: number;
  created_at: string;
  updated_at: string;
}

/** What an organisation sees of the translator the operator provides: only whether it may add its own, never
 *  where the operator's is. */
export interface ProvidedTranslator {
  organisations_may_add_translators: boolean;
}

/** The organisation's translator, the operator's as an organisation sees it, and the rates a save accepts. */
export interface TranslatorSettingsRead {
  /** Absent where the organisation has set none, which is the ordinary state. */
  translator?: Translator | null;
  /** Absent where the operator provides none. */
  provided?: ProvidedTranslator | null;
  /** The sample rates a translator may take, in hertz. */
  sample_rates: number[];
}

/** The organisation's translator as it is set. Sent without a secret, or with an empty one, it keeps the
 *  stored one; without a sample rate it keeps the stored rate (16000 the first time). */
export interface TranslatorSettings {
  endpoint: string;
  secret?: string | null;
  sample_rate?: number | null;
}

/** The translator the operator provides for every organisation, as the operator reads it. */
export interface DeploymentTranslator {
  endpoint: string;
  host: string;
  protected: boolean;
  /** Always true: one is required to store it. */
  has_secret: boolean;
  sample_rate: number;
  /** Off, this is the only translator any organisation uses and none can set its own. */
  organisations_may_add_translators: boolean;
  created_at: string;
  updated_at: string;
}

/** The operator's translator as it is set. The first save needs a secret. */
export interface DeploymentTranslatorSettings {
  endpoint: string;
  secret?: string | null;
  sample_rate?: number | null;
  organisations_may_add_translators?: boolean | null;
}

/** How the connection to a mail server is protected. `plain` is refused to anything but loopback. */
export type MailSecurity = "starttls" | "tls" | "plain";

/** A mail server as read back: whether it has a password, never the password. */
export interface MailTransport {
  host: string;
  port: number;
  security: MailSecurity;
  username: string | null;
  has_password: boolean;
  from_address: string;
  from_name: string | null;
  updated_at: string;
}

/** A mail server as configured. A null password keeps the stored one for the same user name. */
export interface MailTransportSettings {
  host: string;
  port: number;
  security: MailSecurity;
  username: string | null;
  password: string | null;
  from_address: string;
  from_name: string | null;
}

/** The instance default as an organisation sees it: who the operator signs in as is not included. */
export interface MailInstanceDefault {
  host: string;
  port: number;
  security: MailSecurity;
  from_address: string;
  from_name: string | null;
}

/** Which server a message leaves through. */
export type MailSource = "organisation" | "instance";

/** An organisation's own server, the instance default beside it, and which applies; null when neither. */
export interface OrganisationMail {
  own: MailTransport | null;
  instance_default: MailInstanceDefault | null;
  leaves_through: MailSource | null;
}

/** A test message the server took. */
export interface MailTestSent {
  server: string;
  leaves_through: MailSource;
  from_address: string;
}

/** One part of a recorded call's audio.
 *
 * A call has parts rather than one file because the media engine attaches a recording to its session for
 * the call, and bridging a second party onto an answered caller replaces that session. The recording
 * carries on as a new part; the parts are in `position` order and play back to back. */
export interface CallRecordingPart {
  call_id: string;
  /** Which part of the call this is, counting from one. */
  position: number;
  started_at: string;
  duration_ms: number;
  /** How much storage this part takes, so an operator can see what recording costs them. */
  bytes: number;
  /** How its audio is encoded: what a call is recorded as now is Ogg Opus, older parts are WAV. */
  format: RecordingFormat;
  /** How many channels it holds: two for a call recorded in both directions. */
  channels: number;
}

/** How a recording's audio reached the PBX: a flow's Record step, or another PBX sending it (SIPREC). */
export type RecordingSource = "own" | "siprec";

/** How a recording's bytes are encoded. */
export type RecordingFormat = "wav" | "ogg_opus";

/** Which way a recorded call went: came in, went out through a carrier, or stayed inside the PBX. */
export type CallDirection = "inbound" | "outbound" | "internal";

/** The call a recording is of. */
export interface RecordedCall {
  /** The call's own id, the one `/calls/{id}/recording` takes. */
  id: string;
  sip_call_id: string;
  caller_number: string;
  caller_name: string;
  called_number: string;
  /** Null for a recording session another PBX sent (SIPREC): its metadata does not say which way the call went. */
  direction: CallDirection | null;
  /** For a recording session another PBX sent (SIPREC): the address of the recording client. Null for every other
   *  call, and for a session recorded before it was kept. */
  siprec_source: string | null;
  /** For a recording session sent to the PBX's address rather than to an organisation's domain: the participant
   *  number that selected this organisation. Null for every other call, and for a session attributed by domain. */
  siprec_selected_by: string | null;
  started_at: string;
  ended_at: string;
  duration_ms: number;
}

/** One recording across calls: one part of a call's recording, with its call. */
export interface Recording {
  id: string;
  /** Which part of its call this is, counting from one. */
  position: number;
  source: RecordingSource;
  format: RecordingFormat;
  channels: number;
  started_at: string;
  duration_ms: number;
  /** How much storage it takes. */
  bytes: number;
  call: RecordedCall;
}

/** A page of recordings, newest first, and the cursor for the next page (null on the last). */
export interface RecordingPage {
  recordings: Recording[];
  next: string | null;
}

export interface VoicemailMessage {
  id: string;
  caller_number: string | null;
  caller_name: string | null;
  received_at: string;
  duration_ms: number;
  /** Played back at least once. An unheard message is what keeps the waiting light on. */
  heard: boolean;
  /** When retention will delete it; null while nothing will (no policy, or a legal hold). */
  expires_at: string | null;
}

export interface Mailbox {
  id: string;
  name: string;
  greeting: string | null;
  max_message_secs: number | null;
  /**
   * The extension this mailbox belongs to, or null for one a team shares. It is also whose phone shows
   * its message-waiting light: a phone is told about the mailbox it owns and no other.
   */
  extension: string | null;
  /** The users an administrator gave this mailbox to, when a team shares it. Always empty for a mailbox of
   *  an extension's own, which whoever holds the extension reads. */
  members: string[];
  /** Whether a new message is emailed to the mailbox's people, and whether the recording goes with it. */
  email_delivery: EmailDelivery;
}

/**
 * Whether a new message is emailed: not at all, as a note with a link to listen here, or with the recording
 * attached, which sends it off the box. It goes to whoever holds the extension of a mailbox of its own, and
 * to the members of a shared one.
 */
export type EmailDelivery = "off" | "notify" | "attach";

export interface MailboxSettings {
  name: string;
  greeting: string | null;
  max_message_secs: number | null;
  /** Off when left out, so a change that leaves it out turns it off. */
  email_delivery: EmailDelivery;
}

export type Day = "mon" | "tue" | "wed" | "thu" | "fri" | "sat" | "sun";

export interface WeeklyRule {
  days: Day[];
  start: string;
  end: string;
}

export interface HolidayHours {
  start: string;
  end: string;
}

export interface Holiday {
  name: string;
  /** The first day, `YYYY-MM-DD`. */
  from: string;
  /** The last day, included: the same as `from` for a holiday of one day. */
  to: string;
  /** Only these hours of each day; absent for whole days. */
  hours?: HolidayHours;
  annual: boolean;
}

export interface Schedule {
  name: string;
  time_zone: string;
  weekly: WeeklyRule[];
  holidays: Holiday[];
}

export type ScheduleOutcome = "inside" | "outside" | "holiday";
export type OverrideReset = "manual" | "next_change";

export interface ScheduleOverride {
  forced: ScheduleOutcome;
  set_at: string;
  reset: OverrideReset;
}

export interface ScheduleRecord extends Schedule {
  id: string;
  override: ScheduleOverride | null;
  summary: string[];
  updated_at: string;
}

export interface ScheduleStatus {
  outcome: ScheduleOutcome;
  explanation: string;
  forced: boolean;
  next_change: string | null;
}

/** A flow that names something, and which of its documents do. */
export interface FlowUse {
  flow_id: string;
  /** The flow's name. */
  flow: string;
  draft: boolean;
  live: boolean;
}

/**
 * What a dialled feature code does.
 *
 * A pickup carries no settings: `*8` takes whatever is ringing and `*8201` takes 201's call, so whose
 * call is taken comes from the digits dialled after the code rather than from the row. One code
 * therefore serves every extension of the organisation.
 *
 * The last three change the extension of the phone that dialled the code, and name no extension: a
 * forward takes its target from the digits dialled after it (`*72201`), and none of them can reach a
 * colleague's settings.
 */
export type FeatureAction =
  | { kind: "set_toggle"; toggle: string; state: "on" | "off" | "flip" }
  | { kind: "pick_up" }
  | { kind: "set_do_not_disturb"; state: "on" | "off" | "flip" }
  | { kind: "forward"; when: ForwardWhen }
  | { kind: "cancel_forward"; when: ForwardWhen | "all" };

/** Which of an extension's three forwards: every call, a call that finds the phone busy, one it rings unanswered. */
export type ForwardWhen = "always" | "busy" | "no_answer";

/**
 * A dialled string that is a feature rather than a destination.
 *
 * The code is its own identity, so there is no id and no rename: changing a code is claiming another
 * one and giving this one up.
 */
export interface FeatureCode {
  /** What a phone dials. Always starts with * or #, which is what keeps it out of every number range. */
  code: string;
  name: string;
  action: FeatureAction;
  /** A prompt played when the code did what it says, or null to hang up without a word. */
  confirmation: string | null;
  created_at: string;
}

/** A feature code as created or changed. */
export interface FeatureCodeSettings {
  code: string;
  name: string;
  action: FeatureAction;
  confirmation?: string | null;
}

export interface Toggle {
  id: string;
  name: string;
  on: boolean;
  changed_at: string;
  /** The flows whose draft or live version branches on it, by name. */
  used_in: FlowUse[];
}

export type QueueStrategy = "ring_all" | "linear" | "least_recent" | "fewest_calls" | "weighted";

/** An agent of a queue: a phone (`extension`) or a voice bot (`bot`, with the most calls it takes at once), never
 *  both. A bot never logs in, so `dynamic` is always false for one. */
export interface QueueMember {
  extension?: string;
  bot?: string;
  priority: number;
  dynamic: boolean;
  max_concurrent?: number | null;
  /** Its relative weight under `weighted`: shown as its share of the members' total. Absent is 1, and only a
   *  `weighted` queue accepts one that is not. */
  weight?: number;
}

export interface QueueAnnouncements {
  every_secs: number;
  position: boolean;
  prompt: string | null;
}

export interface QueueSettings {
  name: string;
  strategy: QueueStrategy;
  max_wait_secs: number;
  join_when_empty: boolean;
  leave_when_empty: boolean;
  hold_music: string | null;
  announcements: QueueAnnouncements | null;
  agent_ring_secs: number;
  agent_retry_secs: number;
  wrap_up_secs: number;
  members: QueueMember[];
}

/** One of a queue's phones and its login, as `GET /queues/agents` and `GET /queues/{id}/agents` give it. */
export interface AgentLogin {
  extension: string;
  /** Whether the phone logs in at all; one that does not is always in the queue. */
  dynamic: boolean;
  logged_in: boolean;
  logged_in_at: string | null;
  /** On a break: still in the queue and offered no caller. */
  paused: boolean;
  paused_at: string | null;
  pause_reason: string | null;
}

/** A queue with the phones the signed-in user may see in it: for a member, their own. */
export interface QueueAgents {
  queue: { id: string; name: string };
  agents: AgentLogin[];
}

/** What to change of an agent; what is left out stays as it is. */
export interface AgentChange {
  logged_in?: boolean;
  paused?: boolean;
  reason?: string;
}

export interface QueueRecord extends QueueSettings {
  id: string;
  updated_at: string;
}

export type Severity = "warning" | "error";

export interface Issue {
  severity: Severity;
  code: string;
  node?: string;
  port?: string;
  message: string;
}

export interface Validation {
  issues: Issue[];
}

/** Which way the calls a flow handles are going. Its entry block decides it. */
export type FlowDirection = "inbound" | "outbound";

export interface FlowSummary {
  id: string;
  name: string;
  revision: number;
  live_version: number | null;
  latest_version: number | null;
  numbers: string[];
  /** The blocks of consecutive numbers the live version claims, both ends written out. */
  ranges: NumberRange[];
  /** Whether the live version takes every other number of the organisation. */
  catch_all: boolean;
  draft_changed: boolean;
  updated_at: string;
  /** Which way its calls go, from its entry block. */
  direction: FlowDirection;
  /** Whether it is the organisation's default outbound flow. Read from the list by anybody who may read
   *  flows; choosing it is the settings section's. */
  default_outbound: boolean;
}

export interface FlowRecord extends FlowSummary {
  draft: Flow;
  validation: Validation;
}

export interface FlowVersion {
  version: number;
  published_at: string;
  published_by: string | null;
  numbers: string[];
  ranges: NumberRange[];
  catch_all: boolean;
  live: boolean;
}

export type PublishOutcome =
  | { result: "published"; version: number; validation: Validation }
  | { result: "refused"; validation: Validation };

export type MakeLiveOutcome =
  | ({ result: "live" } & Omit<FlowRecord, "validation">)
  | { result: "refused"; validation: Validation };

export type PhoneState = "available" | "busy" | "unavailable";

export interface Phone {
  state: PhoneState;
  answer_after_ms: number | null;
}

export interface KeyPress {
  at_ms: number;
  key: string;
}

export interface SimulateRequest {
  flow: Flow;
  local_time: string;
  time_zone?: string;
  caller_number: string;
  caller_name?: string;
  /** The caller withheld their identity; an extension that rejects anonymous callers refuses the call. */
  caller_withheld?: boolean;
  dialled_number?: string;
  keys: KeyPress[];
  phones: Record<string, Phone>;
  caller_hangs_up_at_ms?: number | null;
  /** The caller's voicemail recording ends up empty: they left nothing, or no audio was recorded. */
  caller_leaves_no_message?: boolean;
  queue_logins?: Record<string, string[]> | null;
}

export type Outcome =
  | { outcome: "answered"; by: string }
  | { outcome: "answered_by_bot"; bot: string }
  | { outcome: "voicemail_left"; mailbox: string; duration_ms: number }
  | { outcome: "no_message_left"; mailbox: string }
  | { outcome: "hung_up"; node: string }
  | { outcome: "rejected"; node: string; cause: RejectCause }
  /** The caller withheld their identity and the extension called rejects anonymous callers (433). */
  | { outcome: "anonymous_rejected"; node: string; extension: string }
  | { outcome: "dialled_out"; number: string }
  | { outcome: "caller_hung_up"; node?: string }
  | { outcome: "flow_error"; node?: string; message: string }
  /** A voice bot transferred the caller, to a destination's name or a number, `cold`, `warm` or by `refer`. */
  | { outcome: "transferred"; to: string; mode: string };

/** How a call in the history ended: a flow's [`Outcome`], or a recording session another PBX sent (SIPREC),
 *  recorded and kept, which ran no flow. The simulator only ever answers an `Outcome`. */
export type CallOutcome = Outcome | { outcome: "siprec_recorded" };

/** What came of a voice bot's transfer. */
export type TransferVerdict =
  | "completed"
  | "declined"
  | "no_answer"
  | "busy"
  | "refused"
  | "failed"
  | "queued"
  | "failover";

/** How a caller's wait in a queue ended. */
export type QueueExit = "answered" | "abandoned" | "failed_over" | "broke_out" | "ended";

export type Step =
  /** `target` says what the block is as a step of the call's history (who it rings, which queue it holds the
   *  caller in), for a block that is one; left out for one that only routes, and on a line written before it. */
  | { step: "entered"; block: string; target?: { kind: string; extension?: string; name?: string } }
  | { step: "left"; port: string; reason: string }
  | { step: "note"; text: string }
  | { step: "connected"; extension: string }
  | { step: "connected_to_bot"; bot: string }
  /** The call joined a queue's line, and left it: the time between the two is how long the caller waited. */
  | { step: "joined_queue"; queue: string; name?: string }
  | { step: "left_queue"; queue: string; result: QueueExit }
  /** The call was handed to another flow, `version` of it. The lines after this one, until the next of these,
   *  name blocks of that flow; lines before the first name blocks of the flow the call entered. */
  | { step: "entered_flow"; flow: string; version: number }
  /** One transfer a voice bot asked for, refused or failed ones included. */
  | {
      step: "transfer";
      to: string;
      mode: string;
      verdict: TransferVerdict;
      reason?: string;
      /** A warm transfer's consult: whether the destination answered, and whether it took the call. */
      consult?: { answered: boolean; accepted: boolean };
    }
  | { step: "finished"; outcome: Outcome };

export type TraceEntry = { offset_ms: number; at: string; node?: string } & Step;

/** One line of a finished call's path, as the live call wrote it. */
export type RecordedTraceEntry = { at: string; node?: string } & Step;

/** A call from the call history. */
export interface CallRecord {
  id: string;
  sip_call_id: string;
  dialled_number: string;
  caller_number: string;
  caller_name: string;
  /** The organisation's own extension whose registered phone placed the call. Null for a call from anywhere
   *  else, and for a call recorded before this was kept. */
  caller_extension: string | null;
  /** For a member: the call rang one of their extensions and none of their phones answered it. Null for an
   *  administrator, for whom a call is nobody's in particular to have missed. */
  missed: boolean | null;
  /**
   * The flow the call entered, while that flow still exists, and the name it has now. Both are null
   * for a call that entered no stored flow: a deleted flow (version kept) or an internal call to an
   * extension, which is handled by an auto-generated flow and has version 0.
   */
  flow_id: string | null;
  flow_name: string | null;
  flow_version: number;
  started_at: string;
  ended_at: string;
  /** The final response siphon-pbx sent; null when the caller hung up before one was due. */
  final_code: number | null;
  outcome: CallOutcome;
  trace: RecordedTraceEntry[];
  /**
   * Every leg the call placed, in the order they were placed. The call's own `sip_call_id` names the leg
   * it arrived on and is not repeated here. Empty for a call that rang nobody, and for one recorded
   * before legs were kept.
   */
  legs: CallLeg[];
  /** `api` for a call this PBX placed because an API token asked it to, `siprec` for a recording session another
   *  PBX sent (SIPREC), `sip` for every other call that arrived over SIP. */
  origin: "api" | "sip" | "siprec";
  /** The token that asked for a call placed through the API: its id while it still exists, and its name as it
   *  was then. Null for every other call. */
  api_token: { id: string | null; name: string } | null;
  /** The trunk the call used, while it still exists, and its name now: for a call placed through the API
   *  the one it left through, for a call that arrived over SIP the one it came in on. `origin` says which.
   *  Null for a call from a phone, and for one from an address no trunk of the organisation owns. */
  trunk_id: string | null;
  trunk_name: string | null;
  /** When the caller was answered. Null for a call that never was, and for one recorded before this was kept. */
  answered_at: string | null;
  /** Who ended the call. Null for a call placed through the API and for one recorded before this was kept. */
  ended_by: EndedBy | null;
  /** The SIP status siphon-sip reported on the call's end (487 for a CANCEL, a far end's refusal such as 486).
   *  Null when it named none, as for a plain BYE, and for a call recorded before this was kept. */
  hangup_sip_code: number | null;
  /** siphon-sip's reason for the call's end (`bye`, `cancelled`, `ring timeout`). Null for a call recorded
   *  before this was kept. */
  hangup_reason: string | null;
  /** Which way the call went: `internal` is an extension's call to something inside the organisation that never
   *  left through a trunk. Null for a call recorded before this was kept. */
  direction: "inbound" | "outbound" | "internal" | null;
  /** The id of the root call this one was placed on behalf of (a voice bot's callback names the call the bot
   *  asked from). Null for a call nobody placed on behalf of. Not a reference: the root may be gone. */
  linked_call_id: string | null;
  /** The label the caller of the API gave a call it placed (`destination.external_ref`). Absent for every other call. */
  external_ref?: string;
  /** Whether the caller withheld their identity. Null (not false) for a call recorded before this was kept. */
  caller_withheld: boolean | null;
  /** Every voice bot the call was handed to, in order. Null for a call recorded before this was kept; an
   *  empty list is a call no bot was given. */
  voice_bots: CallVoiceBot[] | null;
  /** For a recording session another PBX sent (`origin` `siprec`): its final metadata. Null for every other call. */
  siprec: SiprecSession | null;
  /** For a recording session another PBX sent: the address of the recording client. Null for every other call, and
   *  for a session recorded before it was kept. */
  siprec_source: string | null;
  /** For a recording session sent to the PBX's address rather than to an organisation's domain: the participant
   *  number that selected this organisation. Null for every other call, and for a session attributed by domain. */
  siprec_selected_by: string | null;
  /** Who holds the call against deletion by age, or null when nobody does. An organisation cannot lift the
   *  operator's hold. */
  legal_hold: CallHolder | null;
  /** Whole seconds the call spent translated. Left out of a call that was never translated, which is not the same
   *  as zero: a translation that was asked for and refused reads 0 with a `translation_end_reason`. */
  translated_secs?: number;
  /** Why the last translated stretch ended, as the media engine said it (`ws_closed`, `detached`,
   *  `call_deleted`), `switched_off` when somebody switched it off, or `refused` when the engine would not start it. Left out of a call never translated. */
  translation_end_reason?: string;
}

/** Who placed a call's legal hold. */
export type CallHolder = "operator" | "organisation";

/** What `PUT /calls/{id}/legal-hold` answers. */
export interface CallHold {
  legal_hold: CallHolder;
}

/** A recording session's metadata (RFC 7865) as siphon-sip reports it: who took part, the streams, and which
 *  participant sends which stream. */
export interface SiprecSession {
  session_id: string;
  participants: { participant_id: string; aor: string; name: string | null }[];
  streams: { stream_id: string; label: string; media: string | null }[];
  participant_stream: { participant_id: string; send: string[]; recv: string[] }[];
}

/**
 * Who ended a call, as far as the PBX can tell. `bridged_party` is a hang-up on a call the caller was bridged
 * onto a phone or a carrier for: siphon-sip reports one `bye` whichever of the two sent it.
 */
export type EndedBy = "caller" | "bridged_party" | "bot" | "flow" | "transfer";

/** A call that is up now, as `GET /calls/live` says it. */
export interface LiveCallView {
  /** The call's SIP Call-ID, which `POST /calls/live/{id}/hang-up` takes. */
  id: string;
  /** The node carrying it, which matters only where several nodes share one deployment. */
  node: string;
  caller_number: string;
  caller_name: string;
  dialled_number: string;
  /** The extension of the organisation that placed it, when one of its phones did. */
  caller_extension: string | null;
  direction: "inbound" | "outbound";
  flow_id: string | null;
  flow_name: string;
  flow_version: number;
  /** The block the call is in: its label in the editor, otherwise the kind of block. */
  block: string | null;
  /** Extensions ringing now. */
  ringing: string[];
  /** The extension the caller is talking to, once one answered. */
  connected_to: string | null;
  /** The voice bot that took the call (its id, or `operator`), once one did. Absent for a call no bot has. */
  bot: string | null;
  started_at: string;
  answered_at: string | null;
  /** Whether the two parties are being translated: `ending` while the media engine has not yet said a
   *  switched-off split is over. */
  translation: TranslationState;
}

/** Where a live call's translation stands. */
export type TranslationState = "off" | "on" | "ending";

/** The calls that are up, and the nodes that did not answer (so their calls may be missing). */
export interface LiveCallList {
  calls: LiveCallView[];
  unreachable_nodes: string[];
  /** Whether the organisation has a translator to switch a call to, its own or the operator's. */
  translator_available: boolean;
}

/** A voice bot a call was handed to, and what it reported. */
export interface CallVoiceBot {
  id: string;
  /** The bot's name when the call was recorded; null once the bot was gone. */
  name: string | null;
  /** Null when the call left the bot without a report. */
  report: BotReport | null;
}

/** What a voice bot reported about its conversation. */
export type BotReport =
  | { kind: "chose"; option: string }
  | { kind: "finished" }
  | { kind: "failed"; reason: string }
  | { kind: "transferred"; to: string; mode: string };

/** What became of one leg a call placed. `ringing` is a leg the control plane never reported an end for. */
export type LegOutcome = "ringing" | "answered" | "rejected" | "timeout" | "cancelled" | "unsent" | "other";

/**
 * One leg a call placed: a phone or a carrier it rang, as its own SIP dialog under a Call-ID siphon-sip
 * generated. That Call-ID is what the leg's own captured traffic is filed under.
 */
/** What a leg is: one a dial placed, the consult of a warm transfer, or the target of a desk phone's blind transfer. */
export type LegKind = "branch" | "consult" | "transfer";

export interface CallLeg {
  leg_id: string;
  kind: LegKind;
  sip_call_id: string;
  /** The URI the branch rang; for an extension, the contact its address-of-record resolved to. */
  target: string;
  /** The registered address-of-record the branch was dialled for; null for a URI dialled as written. */
  aor: string | null;
  /** The extension that address-of-record belongs to, when the ring was for one of ours. */
  extension_number: string | null;
  outcome: LegOutcome;
  /** The leg's own final response, where it had one. */
  code: number | null;
  reason: string | null;
  started_at: string;
  ended_at: string | null;
  /** The caller ID the leg presented to the number it dialled: the number, or "withheld". Absent when none. */
  presented_caller?: string;
}

export interface TimedCommand {
  offset_ms: number;
  command: string;
  [field: string]: unknown;
}

export interface TimedQueueAction {
  offset_ms: number;
  queue: string;
  action: string;
  [field: string]: unknown;
}

export interface Simulation {
  start: string;
  time_zone: string;
  dialled_number: string;
  outcome: Outcome;
  duration_ms: number;
  path: string[];
  trace: TraceEntry[];
  commands: TimedCommand[];
  queue_actions: TimedQueueAction[];
  validation: Validation;
}

/** How much of the organisation's own data a drafting may take with it, and so what leaves the machine.
 *
 *  Not a privacy switch on one feature: the two produce different drafts. With the directory a draft
 *  names the extensions and prompts that exist and can be published as it stands; without it the draft
 *  names placeholders an administrator replaces. */
export type CopilotSharing = "the_directory" | "the_flow_language_only";

/** The model a drafting would use, as the console names it, with the host it is reached at. */
export interface CopilotModel {
  name: string;
  endpoint_host: string;
}

/** Whether the copilot can draft, and what doing so would send.
 *
 *  **The disclosure is here even when nothing is configured**, which is what lets the page that offers to
 *  set a model up say what that would mean. Neither sentence is written in the browser: both come from
 *  Rust, beside the code that builds the request, so a page cannot show the copilot without them and they
 *  cannot drift from what is actually sent. */
export interface CopilotAvailability {
  available: boolean;
  /** Why not, where it is not: nothing set up, or more than one so which to use is ambiguous. */
  unavailable_because?: string;
  model?: CopilotModel;
  /** What a drafting sends, sharing the directory. */
  sends: string;
  /** What it sends instead when asked to work from the flow language alone. */
  sends_without_the_directory: string;
  /** How many times one drafting asks the model before it stops. */
  attempts: number;
  max_brief_characters: number;
}

export interface CopilotRequest {
  brief: string;
  sharing: CopilotSharing;
}

/** A drafted flow, what the validator says about it, and the call that shows it working. */
export interface CopilotDraft {
  flow: Flow;
  /** The console reads publishability from this and from nothing else. */
  validation: Validation;
  /** The model's own explanation. Untrusted text: shown as text, never interpreted. */
  notes: string;
  asked: number;
  /** Whether the copilot finished, or ran out of attempts with this as the best it had. */
  settled: boolean;
  /** What this drafting sent, in the sentence the server prints. */
  sends: string;
  /** The call the model proposed, run through the real simulator. */
  demonstration?: Simulation;
  /** Why there is none. Never a reason to withhold the draft. */
  demonstration_problem?: string;
}

/** What the captured RTCP says about how a call sounded. */
export interface Quality {
  reports: number;
  worst_loss_percent: number;
  mean_loss_percent: number;
  worst_jitter_ms: number;
  mean_jitter_ms: number;
  round_trip_ms: number | null;
  mos: number;
}

/** What a captured exchange is, from the first request captured in it. */
export type ExchangeKind = "call" | "registration" | "keepalive" | "subscription" | "other" | "media";

/** An extension or a trunk a captured exchange named. */
export interface NamedPeer {
  /** An extension's number, or a trunk's identifier. */
  id: string;
  /** Null when the peer has since been taken away; the capture keeps no reference to it. */
  name: string | null;
}

/** Who a captured exchange concerns. */
export interface Attributed {
  organisation_id: string;
  organisation: string;
  extension: NamedPeer | null;
  trunk: NamedPeer | null;
  /** Whether a flow of the organisation took the call. Always false for what is not a call. */
  by_flow: boolean;
}

export interface ExchangeSummary {
  /** Null for traffic that names no organisation of this system. */
  attributed: Attributed | null;
  call_id: string;
  kind: ExchangeKind;
  /** The first request's method, uppercase; null when only responses or media were captured. */
  method: string | null;
  started_at: string;
  ended_at: string;
  packets: number;
  sip_packets: number;
  rtcp_packets: number;
  first_line: string | null;
  source_address: string;
  destination_address: string;
  nodes: string[];
}

export interface PacketView {
  captured_at: string;
  protocol: number;
  transport: number;
  source_address: string;
  source_port: number;
  destination_address: string;
  destination_port: number;
  node: string | null;
  summary: string | null;
  offset_ms: number;
  text: string | null;
  bytes: number;
}

export interface ExchangeView {
  attributed: Attributed | null;
  call_id: string;
  started_at: string;
  packets: PacketView[];
  quality: Quality | null;
  truncated: boolean;
}

/** What one of an organisation's access rules does with the addresses in its network. */
export type RuleAction = "allow" | "deny";

/** One of an organisation's own rules about which addresses may use its web interface. Deny wins; with any
 *  allow rule, only allowed networks may; with none, every address may. */
export interface AccessRule {
  id: string;
  action: RuleAction;
  /** CIDR, a single address written as a /32 or /128. */
  network: string;
  note: string;
  created_at: string;
}

/** How a voice bot may hand a caller to a transfer destination. */
export type TransferMode = "cold" | "warm" | "refer";

/** Where a transfer destination takes the call. The PBX's alone: never told to a bot. */
export type TransferTarget =
  | { extension: string }
  | { number: string }
  | { ring_group: string[] }
  | { queue: string };

/** One of the organisation's transfer destinations: a name the bot chooses, what it is told it is for, where it
 *  leads and how it may be reached. */
export interface TransferDestination {
  name: string;
  description: string;
  target: TransferTarget;
  modes: TransferMode[];
  /** What the party rung sees as the caller, for a number reached cold or warm. Absent: whatever the
   *  organisation's outbound flow presents. */
  caller_id?: TransferCallerId;
  /** For a queue: the key a caller presses while waiting to leave the queue and go back to the bot that sent them
   *  there. One of 0-9, * and #. Absent: no way out but an agent or the queue's own failover. */
  breakout_key?: string;
}

/** The caller ID a transfer to a number presents: the original caller's number (a caller who withheld theirs stays
 *  withheld), one of the organisation's own numbers, or anonymous. */
export type TransferCallerId = { kind: "caller" } | { kind: "number"; number: string } | { kind: "withheld" };

/** The organisation's transfer settings as written: the whole list, whether any number is allowed, and the
 *  prompt a caller hears on hold while the bot consults a destination (null: the regional ringback tone, or
 *  silence when silent_hold is on). */
export interface TransferSettings {
  destinations: TransferDestination[];
  allow_any_number: boolean;
  hold_prompt: string | null;
  silent_hold: boolean;
}

/** As read back: also whether the operator lets organisations allow any number at all. */
export interface TransferSettingsView extends TransferSettings {
  any_number_permitted: boolean;
}

/** The operator's policy, for every organisation at once. */
export interface TransferPolicy {
  organisations_may_allow_any_number: boolean;
}

/** A network a recording client of the organisation's may send SIPREC sessions from, as read back. */
export interface SiprecSource {
  network: string;
  note: string;
  created_at: string;
}

/** An organisation's SIPREC settings, and whether the operator lets it change them itself. */
export interface SiprecView {
  enabled: boolean;
  sources: SiprecSource[];
  organisations_may_manage_their_own: boolean;
}

/** An organisation's SIPREC settings as written: the whole of them, so the networks replace the ones there. */
export interface SiprecSettings {
  enabled: boolean;
  sources: { network: string; note: string }[];
}

/** The origins an organisation allows to open its browser SIP connection, as the API reads and writes them: the
 *  whole list. Empty enforces nothing. Each is `https://host[:port]`, or `http://` for localhost. */
export interface WebsocketOrigins {
  origins: string[];
}

/** Whether organisations may manage their own SIPREC settings: one setting for all of them. */
export interface SiprecPolicy {
  organisations_may_manage_their_own: boolean;
}

/** A rule as an administrator adds it. `network` may be one address. */
export interface NewAccessRule {
  action: RuleAction;
  network: string;
  note: string;
}

/** A country as the deployment's geo rules name it: an ISO 3166 alpha-2 code such as `NL`, or `UNK` for an
 *  address no database can place. */
export type GeoCountry = string;

/** A network as the geo rules name it: an autonomous system number, or `UNK`. */
export type GeoAsn = number | "UNK";

/** What one dimension allows and denies. Deny wins; a non-empty allow list admits only what it names. */
export interface GeoLists<T> {
  allow: T[];
  deny: T[];
}

/** The deployment's own country and network rules, the operator's and the same for every site and call. */
export interface GeoRules {
  countries: GeoLists<GeoCountry>;
  asns: GeoLists<GeoAsn>;
}

/** What a loaded database's metadata says. */
export interface GeoDatabase {
  database_type: string;
  /** Seconds since the Unix epoch. */
  build_epoch: number;
}

/** One database: loaded, absent, or refused (with the one loaded before it still in use, if any). */
export type GeoDatabaseState =
  | ({ state: "loaded" } & GeoDatabase)
  | { state: "absent" }
  | { state: "refused"; reason: string; in_use: GeoDatabase | null };

export type GeoDimension = "country" | "asn";

/** `GET /operator/security/geo`. `configured` is whether a geo directory is set at all; `ignored` names the
 *  dimensions whose stored rules are skipped because their database is not loaded. */
export interface GeoStatus {
  configured: boolean;
  country: GeoDatabaseState;
  asn: GeoDatabaseState;
  rules: GeoRules;
  ignored: GeoDimension[];
}

/** The deployment's address rules, which the TLS proxy enforces: networks in CIDR form. A deny wins, a
 *  non-empty `allow` admits only what it names on every site and on SIP over TLS, and a non-empty
 *  `console_allow` admits only what it names at the operator console. */
export interface AddressRules {
  allow: string[];
  deny: string[];
  console_allow: string[];
  /** At most `events` requests from one address in any `window_seconds`, on every HTTPS site; null is no
   *  limit. Absent on a write is the same as null. */
  rate_limit?: RateLimit | null;
}

/** The deployment's rate limit, which the TLS proxy enforces per address (an IPv6 address per /64). */
export interface RateLimit {
  events: number;
  window_seconds: number;
}

/** What a rate limit may be: at least `min_events` in its window and at least `min_events_per_minute` a
 *  minute, so the console itself is never refused. */
export interface RateLimitBounds {
  min_events: number;
  max_events: number;
  min_events_per_minute: number;
  min_window_seconds: number;
  max_window_seconds: number;
  ipv6_prefix: number;
}

/** A wide trunk network the operator approved as exempt from the SIP abuse controls. */
export interface CarrierNetworkApproval {
  network: string;
  approved_at: string;
  approved_by: string;
}

/** A trunk network too wide to be exempt on an organisation's say-so, within no approval yet. */
export interface CarrierNetworkAwaiting {
  network: string;
  organisation_id: string;
  organisation_name: string;
  trunk_id: string;
  trunk_name: string;
}

/** `GET /operator/security/carrier-networks`. A trunk network at least as narrow as the two prefixes is
 *  exempt without an approval. */
export interface CarrierNetworks {
  approved: CarrierNetworkApproval[];
  awaiting: CarrierNetworkAwaiting[];
  exempt_ipv4_prefix: number;
  exempt_ipv6_prefix: number;
}

/** `GET /operator/security/addresses`. `configured` is whether this server has a proxy to load rules into;
 *  `your_address` is the address the request came from as the proxy saw it, which a rule may not refuse. */
export interface AddressStatus {
  configured: boolean;
  console_host: string;
  rules: AddressRules;
  your_address: string;
  rate_limit_bounds: RateLimitBounds;
}

/** The DNS provider a wildcard certificate's challenge records are written through. */
export type DnsProviderKind = "route53" | "cloudflare";

/** The wildcard certificate as stored, with no credential: only whether each is stored. */
export interface WildcardView {
  base: string;
  /** `*.<base>`, the site the proxy serves. */
  site: string;
  provider: DnsProviderKind;
  region: string | null;
  access_key_id: string | null;
  hosted_zone_id: string | null;
  secret_stored: boolean;
  zone_token_stored: boolean;
}

/** `GET /operator/security/certificate`. `issuer` is the authority the proxy issues from: with `internal` the
 *  DNS provider is not used. `issuance` says what can be known about issuance, which the proxy does not
 *  report: never that the certificate was issued. */
export interface CertificateStatus {
  configured: boolean;
  issuer: "acme" | "internal";
  console_host: string;
  wildcard: WildcardView | null;
  issuance: string;
}

/** `PUT /operator/security/certificate`. A credential left out is kept where it still belongs; `zone_token`
 *  null removes the stored one. Fields of the other provider must be left out. */
export interface WrittenWildcard {
  base: string;
  provider: DnsProviderKind;
  region?: string;
  access_key_id?: string;
  secret_access_key?: string;
  hosted_zone_id?: string;
  api_token?: string;
  zone_token?: string | null;
}

// ── Delivering recorded calls to a receiver ─────────────────────────────────────────────────────────

/** Where an organisation's recorded calls go now. */
export type RecordingDeliverySource = "none" | "deployment" | "organisation";

/** The operator's receiver for every organisation. Neither secret is in it. */
export interface DeploymentRecordingDelivery {
  url: string | null;
  has_token: boolean;
  has_signing_secret: boolean;
  organisations_may_set_their_own: boolean;
}

/** The operator's receiver as written. A token is required the first time and kept when left out after. */
export interface DeploymentRecordingDeliverySettings {
  url: string;
  token?: string | null;
  organisations_may_set_their_own?: boolean | null;
}

/** An organisation's own receiver. Neither secret is in it. */
export interface OwnRecordingDelivery {
  url: string;
  enabled: boolean;
  has_token: boolean;
  has_signing_secret: boolean;
}

export interface RecordingDeliveryRead {
  own: OwnRecordingDelivery | null;
  /** The operator's say: false while organisations may not set a receiver of their own. */
  organisations_may_set_their_own: boolean;
  in_use: RecordingDeliverySource;
  /** Where recorded calls go now, when they go anywhere. */
  url: string | null;
}

export interface RecordingDeliverySettings {
  url: string;
  token?: string | null;
  enabled?: boolean | null;
}

/** A write's answer: the settings, and the signing secret **once** when this write made one. */
export type RecordingDeliveryWritten<Settings> = Settings & { signing_secret: string | null };

export type RecordingUploadState = "awaiting_recordings" | "due" | "delivered" | "dead";

/** One recorded call's upload. */
export interface RecordingUpload {
  call_id: string;
  sip_call_id: string;
  call_started_at: string;
  state: RecordingUploadState;
  attempts: number;
  expected_parts: number;
  next_attempt_at: string;
  last_error: string | null;
  last_status: number | null;
  queued_at: string;
  delivered_at: string | null;
  /** False once retention removed the audio, which is when a resend is refused. */
  audio_kept: boolean;
}

// ── Call detail records ─────────────────────────────────────────────────────────────────────────────

/** How a call came out, derived once when the record is frozen. */
export type CdrDisposition = "answered" | "no_answer" | "busy" | "failed" | "cancelled";

/** Null for a recording session another PBX sent, whose direction is not known. */
export type CdrDirection = "inbound" | "outbound" | "internal" | null;

/** Who ended the call; null when it is not known. */
export type CdrHangupBy = "caller" | "bridged_party" | "bot" | "flow" | "transfer" | null;

export type CdrHandlerKind = "voice_bot" | "extension" | "ring_group" | "queue" | "voicemail" | "external" | "flow";

export type CdrLegKind = "ring" | "dial" | "transfer" | "consult";

/** One attempt to reach someone, as the record keeps it. */
export interface CdrLeg {
  position: number;
  kind: CdrLegKind;
  from: string;
  to: string;
  extension: string | null;
  started_at: string;
  answered_at: string | null;
  ended_at: string | null;
  billable_ms: number;
  disposition: CdrDisposition;
  sip_code: number | null;
  /** The caller ID the leg presented to the number it dialled: the number, or "withheld". Absent when none. */
  presented_caller?: string;
}

/** One frozen call detail record (`version` 1; the published schema is docs/schemas/cdr-v1.schema.json). */
export interface Cdr {
  version: 1;
  cdr_id: string;
  /** The call's own id, which the call log opens it by while the call still exists. */
  call_id: string;
  linked_call_id: string | null;
  /** The label the caller of the API gave a call it placed. Absent for every other call. */
  external_ref?: string;
  sip_call_id: string;
  organisation: { id: string; external_ref: string | null; name: string };
  direction: CdrDirection;
  dialled_number: string;
  caller: { number: string; name: string; withheld: boolean | null; extension: string | null };
  callee: { number: string; extension: string | null };
  trunk: { id: string; name: string | null } | null;
  started_at: string;
  answered_at: string | null;
  ended_at: string;
  duration_ms: number;
  billable_ms: number;
  disposition: CdrDisposition;
  hangup: { by: CdrHangupBy; sip_code: number | null; reason: string | null };
  handled_by: { kind: CdrHandlerKind; id: string | null; name: string | null };
  flow: { id: string; version: number; last_step: string | null } | null;
  legs: CdrLeg[];
  /** The queues the caller waited in, in order. Absent when none. */
  queues?: { id: string; name: string | null; joined_at: string; left_at: string; wait_ms: number; result: QueueExit }[];
  recordings: { id: string }[];
  node: string | null;
}

/** A page of records. `next_cursor` is opaque: it is passed back unchanged to carry on. `more` is true when
 *  the page stopped at its limit with records behind it. */
export interface CdrPage {
  cdrs: Cdr[];
  next_cursor: string | null;
  more: boolean;
}

/** Which way a pull walks: `newest` is the console's list, `oldest` what a poller carries on from. */
export type CdrOrder = "oldest" | "newest";

/** Where a record's delivery is. */
export type CdrDeliveryState = "due" | "delivered" | "dead";

/** Which receiver a record is sent to. */
export type CdrReceiver = "deployment" | "organisation";

/** One record's delivery to one receiver. */
export interface CdrDelivery {
  id: number;
  cdr_id: string | null;
  call_id: string;
  organisation_id: string;
  receiver: CdrReceiver;
  state: CdrDeliveryState;
  attempts: number;
  next_attempt_at: string;
  last_error: string | null;
  last_status: number | null;
  queued_at: string;
  delivered_at: string | null;
}

/** The operator's CDR receiver, which gets every organisation's records. Neither secret is in it. */
export type DeploymentCdrDelivery = DeploymentRecordingDelivery;
export type DeploymentCdrDeliverySettings = DeploymentRecordingDeliverySettings;
/** An organisation's own CDR receiver. Neither secret is in it. */
export type OwnCdrDelivery = OwnRecordingDelivery;
export type CdrDeliverySettings = RecordingDeliverySettings;

export interface CdrDeliveryRead {
  own: OwnCdrDelivery | null;
  /** The operator's say: false while organisations may not set a receiver of their own. */
  organisations_may_set_their_own: boolean;
  /** Whether the organisation's own receiver is being sent to now: set, enabled and allowed. */
  own_in_use: boolean;
  /** Where the operator's receiver is, when there is one. It gets this organisation's records as well. */
  deployment_url: string | null;
}

/** Which deliveries a list shows. `before` is the `id` of the last delivery of the page before. */
export interface CdrDeliveryQuery {
  state?: CdrDeliveryState;
  limit?: number;
  before?: number;
  /** The operator's list only. */
  organisation?: string;
}

/** Where a bulk resend starts: at least one of `cursor` and `since`. */
export interface CdrResendFrom {
  receiver: CdrReceiver;
  cursor?: string;
  /** An RFC 3339 time: every record that ended at or after it. */
  since?: string;
}

/** What the deployment keeps for a bounded time. A kind is only accepted once a sweep enforces it (`swept`). */
export type RetentionKind =
  | "call_history"
  | "recordings"
  | "transcripts"
  | "voicemail_heard"
  | "voicemail_unheard"
  | "sip_traces"
  | "audit_log"
  | "delivery_outboxes"
  | "cdrs";

/** The operator's bounds for one kind: a default and the range an organisation may choose within. */
export interface RetentionRule {
  default_days: number;
  min_days: number;
  max_days: number;
  organisations_may_change: boolean;
}

/** What a kind is kept for: for ever, a number of days (`clamped` when the stored value was cut into the
 *  range), or not deleted at all while the organisation is under legal hold. */
export type RetentionEffective =
  | { state: "forever" }
  | { state: "days"; days: number; clamped: boolean }
  | { state: "held" };

/** An organisation's own value for a kind, and who set it. */
export interface RetentionChoice {
  days: number;
  set_by: "organisation" | "operator";
}

/** One kind as an organisation sees it. Only kinds the operator bounded are listed. */
export interface OrganisationRetentionKind {
  kind: RetentionKind;
  default_days: number;
  min_days: number;
  max_days: number;
  /** False shows the operator's value read only. */
  may_change: boolean;
  choice: RetentionChoice | null;
  effective: RetentionEffective;
}

/** `GET /retention`. */
export interface OrganisationRetention {
  /** The operator holds the organisation: nothing is deleted by age while it does. */
  held: boolean;
  kinds: OrganisationRetentionKind[];
}

/** One kind in the operator's policy. */
export interface RetentionKindView {
  kind: RetentionKind;
  swept: boolean;
  rule: RetentionRule | null;
  /** The configured window it falls back to with no rule; null where it is kept for ever. */
  fallback_days: number | null;
}

export interface RetentionLimits {
  voicemail_max_messages: number | null;
  sip_traces_max_bytes: number | null;
}

/** `GET /operator/retention`. */
export interface RetentionPolicyView {
  kinds: RetentionKindView[];
  limits: RetentionLimits;
}

/** What `PUT /operator/retention` takes: the whole policy. A kind left out has its rule removed. */
export interface RetentionPolicy {
  rules: Partial<Record<RetentionKind, RetentionRule>>;
  limits: RetentionLimits;
}

/** An organisation in `GET /operator/retention/organisations`. */
export interface OperatorOrganisationRetention extends OrganisationRetention {
  id: string;
  name: string;
}

/** One kind of stored data, as the operator's Storage page counts it. */
export type StorageKind = "recordings" | "voicemail" | "transcripts" | "call_history" | "audit_log" | "sip_traces";

/** One retention window that bounds a kind (voicemail has two: heard and not yet heard). */
export interface StorageWindow {
  kind: RetentionKind;
  effective: RetentionEffective;
}

/** What one kind holds and what it is kept for. */
export interface StorageKindEntry {
  kind: StorageKind;
  bytes: number;
  rows: number;
  /** When the oldest item was made; null when there is none. */
  oldest_at: string | null;
  retention: StorageWindow[];
}

export interface OrganisationStorage {
  id: string;
  name: string;
  /** The operator holds the organisation: nothing of it is deleted by age. */
  held: boolean;
  total_bytes: number;
  /** Empty before the first measurement. */
  kinds: StorageKindEntry[];
}

/** One entry of a browser's `iceServers`: a TURN or STUN relay and the credential for it. */
export interface IceServer {
  urls: string[];
  username: string;
  credential: string;
}

/** `GET /webrtc/ice-servers`: the relays of every live node, under one short-lived credential. */
export interface IceServers {
  ice_servers: IceServer[];
}

/** One organisation's translated time over the month the Storage page asked for. */
export interface OrganisationTranslationUsage {
  id: string;
  name: string;
  translated_secs: number;
  translated_calls: number;
}

/** Translated seconds per organisation over one calendar month (UTC), for the reseller to bill by. Counted from
 *  the calls that ended in the month, so a call still up is not in it. */
export interface TranslationUsage {
  /** `YYYY-MM`. */
  month: string;
  from: string;
  /** The first instant of the next month. */
  until: string;
  translated_secs: number;
  translated_calls: number;
  /** Every organisation, those with nothing included, by name. */
  organisations: OrganisationTranslationUsage[];
}

/** `GET /operator/storage`: the leader's last measurement, never a live scan, and the month's translated time. */
export interface StorageView {
  /** Null before the first measurement. */
  measured_at: string | null;
  /** The deployment's totals, captured SIP and system audit rows included. */
  totals: StorageKindEntry[];
  organisations: OrganisationStorage[];
  translation: TranslationUsage;
}

/** The cap on translated calls at once for the deployment, with what is in use against it. */
export interface DeploymentTranslationLimit {
  /** Null while there is none, which is unlimited. */
  limit: number | null;
  in_use: number;
}

/** An organisation's cap on translated calls at once, with what it is using. */
export interface OrganisationTranslationLimit {
  id: string;
  name: string;
  /** Null while it has none of its own. */
  limit: number | null;
  in_use: number;
}

/** `GET /operator/translation-limits`, and what each change answers. */
export interface TranslationLimits {
  deployment: DeploymentTranslationLimit;
  organisations: OrganisationTranslationLimit[];
}
