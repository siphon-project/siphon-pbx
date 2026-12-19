// Everything a flow can name, loaded once and refreshed after each change, so every page and the
// flow editor show the same names.

import { useEffect, useSyncExternalStore } from "react";
import { api } from "./api/client";
import type {
  Choices,
  Extension,
  FeatureCode,
  FlowSummary,
  Mailbox,
  OrganisationNumber,
  Prompt,
  AnnouncementEndpoint,
  ProvidedAnnouncementEndpoint,
  ProvidedVoiceBot,
  QueueRecord,
  ScheduleRecord,
  Toggle,
  TransferDestination,
  Trunk,
  VoiceBot,
} from "./api/types";
import { toastError } from "./components/Toasts";

export interface Directory {
  loaded: boolean;
  extensions: Extension[];
  prompts: Prompt[];
  mailboxes: Mailbox[];
  schedules: ScheduleRecord[];
  toggles: Toggle[];
  featureCodes: FeatureCode[];
  queues: QueueRecord[];
  trunks: Trunk[];
  /** The numbers the organisation owns, which a flow may claim and a caller ID is chosen from. */
  numbers: OrganisationNumber[];
  voiceBots: VoiceBot[];
  /** The organisation's announcement endpoints, which a remote announcement block picks one of. */
  announcementEndpoints: AnnouncementEndpoint[];
  /** The bot the operator provides, when there is one: none or one entry. A list, so it is loaded, emptied on
   *  sign-out and refreshed by the same machinery as every other part. */
  providedVoiceBot: ProvidedVoiceBot[];
  /** The announcement endpoint the operator provides, when there is one: none or one entry, loaded as
   *  `providedVoiceBot` is. A remote announcement block may name it beside the organisation's own. */
  providedAnnouncementEndpoint: ProvidedAnnouncementEndpoint[];
  /** The organisation's transfer destinations, which a voice block may narrow its bot to by name. */
  transferDestinations: TransferDestination[];
  /** The organisation's flows, which a go to flow block picks one of and a simulation names. */
  flows: FlowSummary[];
}

type Part = Exclude<keyof Directory, "loaded">;

// Declared before the state it is used to build. `Record<Part, ...>` is what makes this list complete:
// a kind added to `Directory` and not given a loader here is a type error, so `Object.keys(loaders)` is
// every kind there is and nothing else has to repeat the list.
const loaders: Record<Part, () => Promise<Directory[Part]>> = {
  extensions: api.extensions.list,
  prompts: api.prompts.list,
  mailboxes: api.mailboxes.list,
  schedules: api.schedules.list,
  toggles: api.toggles.list,
  featureCodes: api.featureCodes.list,
  queues: api.queues.list,
  trunks: api.trunks.list,
  numbers: api.trunks.numbers.list,
  voiceBots: api.voiceBots.list,
  announcementEndpoints: api.announcementEndpoints.list,
  providedVoiceBot: async () => {
    const provided = await api.providedVoiceBot.get();
    return provided ? [provided] : [];
  },
  providedAnnouncementEndpoint: async () => {
    const provided = await api.providedAnnouncementEndpoint.get();
    return provided ? [provided] : [];
  },
  transferDestinations: async () => (await api.transferDestinations.get()).destinations,
  flows: api.flows.list,
};

/**
 * Nothing loaded: the state before a sign-in and after a sign-out.
 *
 * Built from `loaders` rather than written out, because written out it was written out twice and the two
 * copies disagreed — the sign-out one had no `trunks`, so one organisation's carrier names stayed in the
 * flow editor's pickers after signing in as another.
 */
export function emptyDirectory(): Directory {
  const empty: Directory = { loaded: false } as Directory;
  for (const part of Object.keys(loaders) as Part[]) {
    (empty as Record<Part, unknown>)[part] = [];
  }
  return empty;
}

let state: Directory = emptyDirectory();
const listeners = new Set<() => void>();
let loading: Promise<void> | null = null;
/** Whether whoever is signed in may load it. Every list in it is an administrator's, so for a member each
 *  would answer admin_only; the app says which before it renders anything that reads the directory. */
let allowed: "lists" | "choices" | "none" = "lists";
/** The parts whose own lists this user may read; the others are refused to them. Every part unless said. */
let listed: ReadonlySet<Part> | null = null;

/** Say how the directory may be loaded, before the pages that read it render (see `directorySource`), and
 *  which parts may come from their own lists (`listedParts`): a member holds only some, an administrator all. */
export function allowDirectory(source: "lists" | "choices" | "none", parts?: readonly Part[]): void {
  allowed = source;
  // No parts named: every list for the lists, none for the read-only route (which carries them all).
  listed = parts ? new Set(parts) : source === "choices" ? new Set() : null;
}

/**
 * The directory as the read-only `/directory` route answers it, for a member granted `flows` and no section
 * that owns the lists behind it. It has the names and ids a picker shows and the few figures a block's card
 * and the simulator read (opening hours in words, who staffs a queue); every other field of a record is a
 * setting that route does not carry, so it is left at an empty value and nothing the designer renders reads
 * it. The cast is that one fact, kept in one place.
 */
export function fromChoices(choices: Choices): Omit<Directory, "loaded"> {
  const stamp = "";
  return {
    extensions: choices.extensions.map((extension) => ({
      ...extension,
      holder: null,
      outbound_caller_id: null,
      outbound_flow_id: null,
      registration_allowed: true,
      do_not_disturb: false,
      withhold_caller_id: false,
      reject_anonymous: false,
      forwarding: { always: null, busy: null, no_answer: null, no_answer_seconds: 20 },
    })),
    prompts: choices.prompts.map((prompt) => ({ ...prompt, sample_rate: 0, channels: 0, size_bytes: 0, created_at: stamp })),
    mailboxes: choices.mailboxes.map(
      (mailbox) =>
        ({
          id: mailbox.id,
          name: mailbox.name,
          extension: mailbox.extension,
          greeting: mailbox.has_greeting ? "greeting" : null,
          max_message_secs: null,
          members: [],
          email_delivery: "off",
        }) as Mailbox,
    ),
    schedules: choices.schedules.map(
      (schedule) =>
        ({
          id: schedule.id,
          name: schedule.name,
          summary: schedule.summary,
          holidays: Array.from({ length: schedule.holidays }),
          weekly: [],
          override: null,
        }) as unknown as ScheduleRecord,
    ),
    toggles: choices.toggles.map((toggle) => ({ ...toggle, changed_at: stamp, used_in: [] })),
    featureCodes: choices.feature_codes as unknown as FeatureCode[],
    queues: choices.queues.map(
      (queue) =>
        ({
          id: queue.id,
          name: queue.name,
          max_wait_secs: queue.max_wait_secs,
          members: [
            ...queue.members.map((extension) => ({ extension, priority: 1, dynamic: false })),
            ...(queue.bots ?? []).map((bot) => ({ bot, priority: 1, dynamic: false })),
          ],
        }) as unknown as QueueRecord,
    ),
    trunks: choices.trunks as unknown as Trunk[],
    // The numbers alone: which trunk holds each and its label are the Trunks section's.
    numbers: choices.numbers.map((entry) => ({ ...entry, id: "", label: null, trunk: null, created_at: stamp })),
    voiceBots: choices.voice_bots as unknown as VoiceBot[],
    announcementEndpoints: choices.announcement_endpoints as unknown as AnnouncementEndpoint[],
    providedAnnouncementEndpoint: choices.provided_announcement_endpoint ? [choices.provided_announcement_endpoint] : [],
    providedVoiceBot: choices.provided_voice_bot ? [choices.provided_voice_bot] : [],
    transferDestinations: choices.transfer_destinations as unknown as TransferDestination[],
    flows: choices.flows.map((flow) => ({
      ...flow,
      revision: 0,
      latest_version: flow.live_version,
      numbers: [],
      ranges: [],
      catch_all: false,
      draft_changed: false,
      updated_at: stamp,
    })),
  };
}

function set(update: Partial<Directory>): void {
  state = { ...state, ...update };
  for (const listener of listeners) listener();
}

/** Reload some parts of the directory, or all of it. */
export async function refresh(...parts: Part[]): Promise<void> {
  if (allowed === "none") return;
  const asked = parts.length ? parts : (Object.keys(loaders) as Part[]);
  // The parts this user may list themselves, then (for a flows holder) the rest from the read-only route.
  const own = asked.filter((part) => listed === null || listed.has(part));
  const rest = allowed === "choices" ? asked.filter((part) => !own.includes(part)) : [];
  try {
    const [values, choices] = await Promise.all([
      Promise.all(own.map((part) => loaders[part]())),
      rest.length ? api.directory() : Promise.resolve(null),
    ]);
    const update: Partial<Directory> = { loaded: true };
    own.forEach((part, index) => {
      (update as Record<Part, unknown>)[part] = values[index];
    });
    if (choices) {
      const fromRoute = fromChoices(choices);
      for (const part of rest) (update as Record<Part, unknown>)[part] = fromRoute[part];
    }
    set(update);
  } catch (error) {
    toastError(error);
  }
}

/** `list` with `record` in it: in place of the entry with its id, or at the end when none has it. */
export function withRecord<T extends { id: string }>(list: T[], record: T): T[] {
  return list.some((entry) => entry.id === record.id)
    ? list.map((entry) => (entry.id === record.id ? record : entry))
    : [...list, record];
}

/** The parts of the directory whose entries have an id. */
// Not `voiceBots`, though a bot has an id: nothing calls `remember` for one. A bot is made on its own page
// rather than in the editor's drawer, so there is no save whose answer has to reach a picker before the
// reload does — the same reason `trunks` is not here either.
type Keyed = "prompts" | "mailboxes" | "schedules" | "toggles" | "queues";

/**
 * Put what the API answered a save with into the directory at once, so a block that picks it shows its
 * name even when the reload that should follow fails. That reload puts the list in the server's order.
 */
export function remember<P extends Keyed>(part: P, record: Directory[P][number]): void {
  const update: Partial<Directory> = {};
  (update as Record<Part, unknown>)[part] = withRecord(state[part] as { id: string }[], record);
  set(update);
}

/** Forget everything, on sign-out. */
export function clearDirectory(): void {
  loading = null;
  set(emptyDirectory());
}

export function useDirectory(): Directory {
  const current = useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => state,
    // The same snapshot when a page is rendered to markup, which is how a page's tests read it.
    () => state,
  );
  useEffect(() => {
    if (allowed !== "none" && !state.loaded && !loading) {
      loading = refresh().finally(() => {
        loading = null;
      });
    }
  }, []);
  return current;
}

export function extensionName(directory: Directory, number: string): string | undefined {
  return directory.extensions.find((extension) => extension.number === number)?.name;
}
