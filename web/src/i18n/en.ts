// The app's text in English, and the source of truth for every other language.
//
// Keys are flat and dotted by area (`account.`, `format.`, `settings.`...), so a key reads as where it is
// shown and a search for one finds every use. A value is either a string or, for text that depends on a
// number, a plural with a `one` and an `other` form chosen by `Intl.PluralRules`; a plural is always given
// `count`. `{name}` in a value is a placeholder its caller fills in, and `t()` only accepts the parameters
// the English text names, so a missing or misspelt one fails `tsc`.
//
// Another language is typed `Messages`: a key added here and not there fails `tsc`, and the parity test in
// `i18n.test.ts` holds each translation to the same placeholders and the same plural shape.

/** Text that depends on a number: the form for one, and the form for every other count. */
export interface Plural {
  readonly one: string;
  readonly other: string;
}

export const en = {
  // The languages themselves, each in its own language, which is how a picker lists them so that somebody
  // who cannot read the current one still finds theirs.
  "locale.name.en": "English",
  "locale.name.nl": "Nederlands",

  // Choosing a language, from the account menu.
  "account.language": "Language",
  "account.language.automatic": "Automatic",
  "account.language.automatic.user": "The organisation's language, or else your browser's.",
  "account.language.automatic.operator": "Your browser's language.",
  "account.language.close": "Close",

  // The language an organisation's people see until they choose one, on its Settings page.
  "settings.language.title": "Language",
  "settings.language.label": "Default language",
  "settings.language.hint": "What the organisation's people see until they choose a language of their own.",
  "settings.language.browser": "Each person's browser decides",
  "settings.language.saved": "Default language saved",

  // How times and lengths read (format.ts).
  "format.seconds": "{seconds} s",
  "format.ago.now": "just now",
  "format.ago.minutes": { one: "{count} min ago", other: "{count} min ago" },
  "format.ago.hours": { one: "{count} h ago", other: "{count} h ago" },
  "format.until.expired": "expired",
  "format.until.underAMinute": "in under a minute",
  "format.until.minutes": { one: "in {count} min", other: "in {count} min" },
  "format.until.hours": { one: "in {count} h", other: "in {count} h" },
} as const satisfies Record<string, string | Plural>;

type Source = typeof en;

/** Every key the app has text for. */
export type MessageKey = keyof Source;

/** The shape every language's text has: the same keys, a string where English has one and a plural where
 *  English has one. */
export type Messages = { readonly [K in MessageKey]: Source[K] extends string ? string : Plural };

/** The placeholders named in a piece of text: `"in {count} min"` names `count`. */
type Placeholders<Text extends string> = Text extends `${string}{${infer Name}}${infer Rest}`
  ? Name | Placeholders<Rest>
  : never;

type Value = string | number;

/** The parameters a key takes, read from its English text. */
export type MessageParams<K extends MessageKey> = Source[K] extends Plural
  ? { count: number } & { [Name in Exclude<Placeholders<Source[K]["one"] | Source[K]["other"]>, "count">]: Value }
  : Source[K] extends string
    ? { [Name in Placeholders<Source[K]>]: Value }
    : never;

/** What follows the key in a call to `t()`: nothing for text without placeholders, the parameters otherwise. */
export type MessageArguments<K extends MessageKey> = Source[K] extends string
  ? [Placeholders<Source[K]>] extends [never]
    ? []
    : [params: MessageParams<K>]
  : [params: MessageParams<K>];
