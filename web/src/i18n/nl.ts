// The app's text in Dutch. Typed `Messages`, so a key English has and this file lacks fails `tsc`.
//
// A native reader reviews this file before a translated area ships.
//
// Voice and terms, fixed for every area so the same thing is always called the same:
//
// - Informal "je", not "u": the people reading this are an office's own staff and administrators.
// - Sentence case, as the English has it.
//
// | English              | Nederlands             | Why                                                       |
// | -------------------- | ---------------------- | --------------------------------------------------------- |
// | extension            | toestel                | What an office calls the number on a desk; "extensie" is an anglicism. Number: toestelnummer. |
// | trunk                | trunk                  | The term carriers and installers use in Dutch too.        |
// | voicemail            | voicemail              | Common in Dutch; "spraakbericht" for one message.         |
// | mailbox              | voicemailbox           | Distinguishes it from an e-mail mailbox.                  |
// | ring group           | belgroep               | Short and descriptive; "ringgroep" reads as a translation.|
// | queue                | wachtrij               | The standard word.                                        |
// | flow                 | belplan                | A flow decides what happens to a call; "belplan" says that in Dutch where "flow" says nothing. |
// | prompt               | aankondiging           | What the caller hears; "prompt" means nothing to a caller-facing admin. |
// | IVR menu             | keuzemenu              | "Kies 1 voor..." is how callers know it.                  |
// | schedule             | tijdschema             | Opening hours are "openingstijden" where that is meant.   |
// | holiday              | feestdag               |                                                           |
// | override / toggle    | schakelaar             | Something an admin flips by hand.                         |
// | feature code         | functiecode            |                                                           |
// | caller ID            | nummerweergave         | The term Dutch phones and carriers use.                   |
// | transfer             | doorverbinden          | Handing a call on during it.                              |
// | divert / forward     | doorschakelen          | Sending a call elsewhere before it is answered.           |
// | answer / hang up     | opnemen / ophangen     |                                                           |
// | park / pick up       | parkeren / overnemen   |                                                           |
// | call log             | gesprekkenoverzicht    |                                                           |
// | recording            | opname                 |                                                           |
// | transcript           | transcriptie           |                                                           |
// | voice bot            | spraakbot              |                                                           |
// | organisation         | organisatie            |                                                           |
// | administrator        | beheerder              |                                                           |
// | member               | gebruiker              | "Lid" reads as a club membership.                         |
// | operator             | operator               | The platform's operator; "beheerder" is already taken.    |
// | sign in / sign out   | inloggen / uitloggen   |                                                           |
// | two-step sign-in     | inloggen in twee stappen |                                                         |
// | passkey              | passkey                | The name the platforms use in Dutch.                      |

import type { Messages } from "./en";

export const nl: Messages = {
  "locale.name.en": "English",
  "locale.name.nl": "Nederlands",

  "account.language": "Taal",
  "account.language.automatic": "Automatisch",
  "account.language.automatic.user": "De taal van de organisatie, of anders die van je browser.",
  "account.language.automatic.operator": "De taal van je browser.",
  "account.language.close": "Sluiten",

  "settings.language.title": "Taal",
  "settings.language.label": "Standaardtaal",
  "settings.language.hint": "Wat de mensen van de organisatie zien totdat ze zelf een taal kiezen.",
  "settings.language.browser": "De browser van ieder bepaalt het",
  "settings.language.saved": "Standaardtaal opgeslagen",

  "format.seconds": "{seconds} s",
  "format.ago.now": "zojuist",
  "format.ago.minutes": { one: "{count} min geleden", other: "{count} min geleden" },
  "format.ago.hours": { one: "{count} uur geleden", other: "{count} uur geleden" },
  "format.until.expired": "verlopen",
  "format.until.underAMinute": "over minder dan een minuut",
  "format.until.minutes": { one: "over {count} min", other: "over {count} min" },
  "format.until.hours": { one: "over {count} uur", other: "over {count} uur" },
};
