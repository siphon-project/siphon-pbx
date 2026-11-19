// The organisation's identity provider as the settings card edits it: a draft that is the form, what the
// form turns into when saved, and what to say about each choice of ways in. The server checks everything
// again, and fetches the provider's metadata before it stores anything; nothing here is a gate.

import type {
  IdentityProvider,
  IdentityProviderGroupMapping,
  IdentityProviderSettings,
  SignInMethods,
} from "./api/types";

/** The groups claim a provider is read with unless told otherwise. */
export const DEFAULT_GROUPS_CLAIM = "groups";

export interface Draft {
  issuer: string;
  clientId: string;
  /** A secret typed now. Empty keeps the stored one. */
  secret: string;
  /** Take the stored secret away (a public client, PKCE alone). Ignored while a new one is typed. */
  removeSecret: boolean;
  methods: SignInMethods;
  autoCreate: boolean;
  groupsClaim: string;
  /** Groups at the provider whose members are administrators here, one to a line. */
  adminGroups: string;
  mappings: IdentityProviderGroupMapping[];
}

/** The form for `provider`; for none yet, a blank one that keeps every way in. */
export function draftFrom(provider: IdentityProvider | null): Draft {
  return {
    issuer: provider?.issuer ?? "",
    clientId: provider?.client_id ?? "",
    secret: "",
    removeSecret: false,
    methods: provider ? { ...provider.methods } : { password: true, passkey: true, oidc: true },
    autoCreate: provider?.auto_create_users ?? false,
    groupsClaim: provider?.groups_claim ?? DEFAULT_GROUPS_CLAIM,
    adminGroups: (provider?.admin_groups ?? []).join("\n"),
    mappings: (provider?.group_mappings ?? []).map((mapping) => ({ ...mapping })),
  };
}

/** Names typed one to a line or separated by commas: trimmed, without blanks or repeats, in the order given. */
export function splitGroups(text: string): string[] {
  const seen = new Set<string>();
  const names: string[] = [];
  for (const part of text.split(/[\n,]/)) {
    const name = part.trim();
    if (name && !seen.has(name)) {
      seen.add(name);
      names.push(name);
    }
  }
  return names;
}

/** What the form saves: the secret absent to keep it, null to remove it, a value to replace it. */
export function settingsFrom(draft: Draft): IdentityProviderSettings {
  const secret = draft.secret.trim();
  const seen = new Set<string>();
  const mappings = draft.mappings
    .map((mapping) => ({ idp_group: mapping.idp_group.trim(), permission_group_id: mapping.permission_group_id }))
    .filter((mapping) => {
      const key = `${mapping.idp_group}\u0000${mapping.permission_group_id}`;
      if (!mapping.idp_group || !mapping.permission_group_id || seen.has(key)) return false;
      seen.add(key);
      return true;
    });
  const settings: IdentityProviderSettings = {
    issuer: draft.issuer.trim(),
    client_id: draft.clientId.trim(),
    methods: waysIn(draft),
    auto_create_users: draft.autoCreate,
    groups_claim: draft.groupsClaim.trim() || DEFAULT_GROUPS_CLAIM,
    admin_groups: splitGroups(draft.adminGroups),
    group_mappings: mappings,
  };
  if (secret) settings.client_secret = secret;
  else if (draft.removeSecret) settings.client_secret = null;
  return settings;
}

/** Whether the draft has what an identity provider needs to be offered: the issuer and the client. */
export function providerConfigured(draft: Pick<Draft, "issuer" | "clientId">): boolean {
  return Boolean(draft.issuer.trim() && draft.clientId.trim());
}

/** The ways in the draft saves: the provider's switch counts only where a provider is configured. */
export function waysIn(draft: Draft): SignInMethods {
  return { ...draft.methods, oidc: draft.methods.oidc && providerConfigured(draft) };
}

/** Why the form cannot be saved yet; null when it can. */
export function problem(draft: Draft): string | null {
  if (!waysIn(draft).password && !waysIn(draft).passkey && !waysIn(draft).oidc) {
    return "Keep at least one way to sign in on: a password, a passkey or the identity provider.";
  }
  if (!draft.issuer.trim()) return "Give the issuer, the address of your identity provider.";
  if (!draft.clientId.trim()) return "Give the client ID your provider issued for this organisation.";
  const half = draft.mappings.find((mapping) => Boolean(mapping.idp_group.trim()) !== Boolean(mapping.permission_group_id));
  if (half) return "Each mapping needs both the group at your provider and the permission group it gives.";
  return null;
}

/** Whether saving would change anything, so the button can say there is nothing to save. */
export function changed(draft: Draft, saved: IdentityProvider | null): boolean {
  if (!saved) return true;
  const was = settingsFrom(draftFrom(saved));
  const now = settingsFrom(draft);
  const mappings = (list: IdentityProviderGroupMapping[] | undefined) =>
    (list ?? []).map((mapping) => `${mapping.idp_group}\u0000${mapping.permission_group_id}`).sort();
  return (
    was.issuer !== now.issuer ||
    was.client_id !== now.client_id ||
    was.methods.password !== now.methods.password ||
    was.methods.passkey !== now.methods.passkey ||
    was.methods.oidc !== now.methods.oidc ||
    was.auto_create_users !== now.auto_create_users ||
    was.groups_claim !== now.groups_claim ||
    (was.admin_groups ?? []).join("\n") !== (now.admin_groups ?? []).join("\n") ||
    mappings(was.group_mappings).join("\n") !== mappings(now.group_mappings).join("\n") ||
    now.client_secret !== undefined
  );
}

/** The three switches, in the order the card shows them. */
export const WAYS_IN: Array<{ key: keyof SignInMethods; label: string }> = [
  { key: "password", label: "Password" },
  { key: "passkey", label: "Passkey" },
  { key: "oidc", label: "Identity provider" },
];

/** What to say under the switches; the provider alone is the combination that can lock everybody out. */
export function methodsNote(methods: SignInMethods): { tone: "warn" | "info"; text: string } {
  if (!methods.password && !methods.passkey && methods.oidc) {
    return {
      tone: "warn",
      text: "With only the identity provider on, every password and passkey is refused here, administrators included. If the provider is down or its settings are wrong, nobody can sign in, and only an operator of this PBX can switch passwords and passkeys back on. Keep one of them on until you have signed in through the provider yourself and trust it.",
    };
  }
  if (!methods.password && !methods.passkey && !methods.oidc) {
    return { tone: "warn", text: "At least one way to sign in has to stay on." };
  }
  if (!methods.oidc) {
    return { tone: "info", text: "The provider is kept but not offered on the sign-in page." };
  }
  if (methods.password && methods.passkey) {
    return {
      tone: "info",
      text: "Recommended while you set this up: the sign-in page offers the provider beside passwords and passkeys, so a provider that is down locks nobody out.",
    };
  }
  return {
    tone: "info",
    text: "A way that is off is refused on the sign-in page and by the server. A change that would leave you with no way to sign in yourself is refused when you save.",
  };
}

/** The sentence under the people the provider creates or links, naming exactly what the provider owns. */
export const GROUPS_NOTE =
  "Each sign-in sets what the provider says: a person is put in the permission groups their provider groups map to, and made an administrator when one of the administrator groups is theirs. Only what the provider gave is taken back later. A group or the administrator role set by hand here is never changed by a sign-in.";
