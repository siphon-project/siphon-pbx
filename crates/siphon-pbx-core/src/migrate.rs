//! Schema migrations, written for rolling upgrades.
//!
//! A rolling upgrade runs the old and the new release side by side against one database until the
//! old one has finished its calls. So a migration is either:
//!
//! - **expanding**: it only adds (a table, a nullable column, an index), and the releases before it
//!   keep working. Its `compatible_from` stays at the previous migration's value.
//! - **contracting**: it removes or changes something an older release still uses. Its
//!   `compatible_from` is raised to the first schema version whose release no longer needs it.
//!
//! Two gates follow from that, both enforced here rather than left to the operator:
//!
//! - a release refuses to start against a database migrated past what it can run with: an applied
//!   migration it does not know has `compatible_from` above its own latest version;
//! - a release does not apply a migration while a running instance of an older release would break
//!   under it (see [`crate::instances`]); it reports which instances are in the way instead.
//!
//! Migrations are numbered SQL files embedded in the binary. They run one at a time, each in its own
//! transaction, under an advisory lock so two instances starting together do not race.
//!
//! # Where everything lives
//!
//! Every table, view and sequence of siphon-pbx is in the schema [`SCHEMA`], the bookkeeping table
//! `schema_migrations` included, and the runner always names it with its schema: another application
//! sharing the server may well keep a `schema_migrations` of its own in `public`. A database an earlier
//! release migrated has all of it in `public`, with the bookkeeping there too. That is how the runner
//! tells the two apart ([`Location`]):
//!
//! - bookkeeping in [`SCHEMA`]: the database is current in this respect; migrations run with that schema
//!   as the search path, so what they create lands there;
//! - bookkeeping in `public` and shaped like ours: an upgrade. The migrations before the move (0106) run
//!   with `public` as the search path, exactly as they did when they were written, and 0106 moves the
//!   lot;
//! - no bookkeeping anywhere (a `schema_migrations` in `public` that is not ours counts as none): a new
//!   database. The schema and the bookkeeping are made, and every migration runs in [`SCHEMA`] from the
//!   first, so nothing of ours is ever created in `public` and 0106 has nothing to move.
//!
//! The old release's way of finding its bookkeeping is the reason migration 0106 leaves a view
//! `public.schema_migrations` behind in an upgraded database; its own comment says what for.

use std::time::Duration;

use tokio_postgres::{Client, GenericClient};

use crate::error::Error;

/// One schema change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
    pub version: i32,
    pub name: &'static str,
    /// The oldest schema version whose release still runs correctly once this migration is applied.
    pub compatible_from: i32,
    pub sql: &'static str,
}

/// This release's migrations, oldest first.
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "initial",
        compatible_from: 1,
        sql: include_str!("../migrations/0001_initial.sql"),
    },
    // Expanding: it only adds the capture tables, so a release that knows nothing about them keeps
    // running against this schema.
    Migration {
        version: 2,
        name: "capture",
        compatible_from: 1,
        sql: include_str!("../migrations/0002_capture.sql"),
    },
    // Expanding: it only adds the call history.
    Migration {
        version: 3,
        name: "calls",
        compatible_from: 1,
        sql: include_str!("../migrations/0003_calls.sql"),
    },
    // Expanding: each foreign key it replaces comes back as a composite key with the same action, and
    // every row an older release writes already names rows of its own organisation.
    Migration {
        version: 4,
        name: "tenant references",
        compatible_from: 1,
        sql: include_str!("../migrations/0004_tenant_references.sql"),
    },
    // Expanding: it only adds the operator, hostname and invite tables and a per-organisation e-mail
    // index. The index unique across every organisation stays until a later migration drops it.
    Migration {
        version: 5,
        name: "tenancy",
        compatible_from: 1,
        sql: include_str!("../migrations/0005_tenancy.sql"),
    },
    // Expanding: it only adds the capture claims, filled from the call history there already is.
    Migration {
        version: 6,
        name: "capture claims",
        compatible_from: 1,
        sql: include_str!("../migrations/0006_capture_claims.sql"),
    },
    // Contracting: once one address can have an account in several organisations, a release that
    // looks accounts up by address alone finds more than one, so every running instance must be at
    // schema 7 or newer first.
    Migration {
        version: 7,
        name: "one address per organisation",
        compatible_from: 7,
        sql: include_str!("../migrations/0007_one_address_per_organisation.sql"),
    },
    // Expanding: it only adds the SIP domain, the credentials, the view siphon-sip reads them through
    // and the role it reads as.
    Migration {
        version: 8,
        name: "sip credentials",
        compatible_from: 7,
        sql: include_str!("../migrations/0008_sip_credentials.sql"),
    },
    // Expanding: it only adds the audit log.
    Migration {
        version: 9,
        name: "audit log",
        compatible_from: 7,
        sql: include_str!("../migrations/0009_audit_log.sql"),
    },
    // Expanding: it only adds the API tokens.
    Migration {
        version: 10,
        name: "api tokens",
        compatible_from: 7,
        sql: include_str!("../migrations/0010_api_tokens.sql"),
    },
    // Contracting: an older release reads a rule ending at or before its start as running past
    // midnight and can still save one, which this release refuses to read, so every running instance
    // must be at schema 11 or newer first.
    Migration {
        version: 11,
        name: "opening hours within a day",
        compatible_from: 11,
        sql: include_str!("../migrations/0011_opening_hours_within_a_day.sql"),
    },
    // Contracting: an older release reads and saves a holiday as one date, which this release refuses
    // to read, and cannot read the ranges this migration writes, so every running instance must be at
    // schema 12 or newer first.
    Migration {
        version: 12,
        name: "holiday ranges",
        compatible_from: 12,
        sql: include_str!("../migrations/0012_holiday_ranges.sql"),
    },
    // Contracting, though it only adds tables: a release that knows nothing of second factors signs an
    // account in with its password alone, and would let an account with one on in without it, so every
    // running instance must be at this schema or newer first.
    Migration {
        version: 13,
        name: "second factors",
        compatible_from: 13,
        sql: include_str!("../migrations/0013_second_factors.sql"),
    },
    // Expanding: it only adds the passkeys and their ceremonies, and a release that knows nothing of them
    // signs nobody in with one.
    Migration {
        version: 14,
        name: "passkeys",
        compatible_from: 13,
        sql: include_str!("../migrations/0014_passkeys.sql"),
    },
    // Expanding: it only adds the trunks and their source networks.
    Migration {
        version: 15,
        name: "trunks",
        compatible_from: 13,
        sql: include_str!("../migrations/0015_trunks.sql"),
    },
    // Expanding: Postgres generates the audio's hash from the audio in whichever statement writes it, so
    // a release that knows nothing of it still adds prompts and replaces their audio, and the hash
    // follows. A hash this release wrote itself would stay behind when an older release replaced the
    // audio, and answer 304 to a browser holding the audio from before.
    Migration {
        version: 16,
        name: "prompt audio hash",
        compatible_from: 13,
        sql: include_str!("../migrations/0016_prompt_audio_hash.sql"),
    },
    // Expanding: it only adds the live registration-state tables, which a release that knows nothing
    // of them never reads or writes.
    Migration {
        version: 17,
        name: "registration state",
        compatible_from: 13,
        sql: include_str!("../migrations/0017_registration_state.sql"),
    },
    // Expanding: it only adds a nullable column recording the registrar AoR of a binding, which a
    // release that knows nothing of it never reads or writes.
    Migration {
        version: 18,
        name: "registration aor",
        compatible_from: 13,
        sql: include_str!("../migrations/0018_registration_aor.sql"),
    },
    // Expanding: it only adds the provisioning tokens. A release that knows nothing of them issues
    // no provisioning links and every phone is set up by hand, as before.
    Migration {
        version: 19,
        name: "provisioning tokens",
        compatible_from: 13,
        sql: include_str!("../migrations/0019_provisioning_tokens.sql"),
    },
    Migration {
        version: 20,
        name: "voicemail messages",
        compatible_from: 13,
        sql: include_str!("../migrations/0020_voicemail_messages.sql"),
    },
    // Expanding: it only adds a nullable column holding the organisation's dialling conventions, which
    // a release that knows nothing of it never reads or writes.
    Migration {
        version: 21,
        name: "dialling plan",
        compatible_from: 13,
        sql: include_str!("../migrations/0021_dialling_plan.sql"),
    },
    // Expanding: it only adds a nullable column naming the organisation's outbound flow, which a
    // release that knows nothing of it never reads or writes.
    Migration {
        version: 22,
        name: "outbound flow",
        compatible_from: 13,
        sql: include_str!("../migrations/0022_outbound_flow.sql"),
    },
    // Expanding: it adds a nullable column saying which extension a mailbox belongs to, and gives the
    // extensions there already are one each. A release that knows nothing of it keeps creating and
    // listing mailboxes; the name it holds unique is now unique among the mailboxes it can create.
    Migration {
        version: 23,
        name: "extension mailboxes",
        compatible_from: 13,
        sql: include_str!("../migrations/0023_extension_mailboxes.sql"),
    },
    // Expanding: it adds whether a voicemail message has been heard, and the subscriptions watching an
    // extension's summary. A release that knows neither goes on saving and deleting messages; the new
    // column defaults to false, so every message it writes reads as unheard, and the phones learn the
    // count on their next refresh. Which extension's light a mailbox drives is migration 23's ownership
    // column, not a second one of its own.
    Migration {
        version: 24,
        name: "message waiting",
        compatible_from: 13,
        sql: include_str!("../migrations/0024_message_waiting.sql"),
    },
    // Expanding: it only adds a column saying what the `From` user of a call out carries, defaulting to
    // what every trunk does today, so a release that knows nothing of it keeps presenting the number.
    Migration {
        version: 25,
        name: "carrier identification",
        compatible_from: 13,
        sql: include_str!("../migrations/0025_carrier_identification.sql"),
    },
    // Expanding: it only adds three nullable columns to the captured packets and their indexes, saying
    // which organisation and which of its peers a packet concerns. A release that knows nothing of them
    // writes NULL, which reads as traffic nobody has been attributed, the same as every row before it.
    Migration {
        version: 26,
        name: "capture attribution",
        compatible_from: 13,
        sql: include_str!("../migrations/0026_capture_attribution.sql"),
    },
    // Contracting: captured traffic is partitioned by the day instead of by the month, and a release
    // that knows only months cannot create the partition tomorrow's traffic needs — its monthly range
    // overlaps the days there now, so the create fails and the traffic is lost when the day turns. Left
    // alone against this schema it would also never prune again, since it reads a month out of a
    // partition's name. So every running instance must be at schema 27 or newer first.
    Migration {
        version: 27,
        name: "capture by the day",
        compatible_from: 27,
        sql: include_str!("../migrations/0027_capture_by_the_day.sql"),
    },
    // Expanding: it only adds the two tables an organisation's AI providers and voices live in. A
    // release that knows nothing of them configures none, which is the state every organisation is in
    // until somebody configures one, so nothing it does is affected. `compatible_from` stays at the
    // previous migration's 27 rather than dropping back: 27 contracts, and an expanding migration after
    // it cannot make an older release work again.
    Migration {
        version: 28,
        name: "ai providers",
        compatible_from: 27,
        sql: include_str!("../migrations/0028_ai_providers.sql"),
    },
    // Expanding: it only adds one column to a trunk, saying which diversion headers a call diverted out
    // through it carries, defaulting to both. A release that knows nothing of it never reads it and its
    // inserts take the default, which is the behaviour every trunk had before the setting existed.
    Migration {
        version: 29,
        name: "diversion headers",
        compatible_from: 27,
        sql: include_str!("../migrations/0029_diversion_headers.sql"),
    },
    // Expanding: it adds the table the models for recognising speech and for asking a language model
    // live in, beside the voices from 28, and widens one CHECK so a provider's kind may be a fourth one.
    // A release that knows nothing of it sets none up. The one thing such a release cannot do is read a
    // provider stored under the new kind — its own list of kinds does not have it, so it reports that row
    // as corrupt — which affects the AI providers page and nothing a call goes through, so it does not
    // contract. `compatible_from` stays at 27, which 27 itself raised it to.
    Migration {
        version: 30,
        name: "ai models",
        compatible_from: 27,
        sql: include_str!("../migrations/0030_ai_models.sql"),
    },
    // Expanding: one new table for the legs a call placed. A release that knows nothing of it writes no
    // legs and reads none, which is what every call recorded before this has. `compatible_from` stays at
    // 27 for the same reason as 28.
    Migration {
        version: 31,
        name: "call legs",
        compatible_from: 27,
        sql: include_str!("../migrations/0031_call_legs.sql"),
    },
    // Expanding: it only adds the one table an organisation's voice bot lives in. A release that knows
    // nothing of it configures none, which is the state every organisation is in until somebody
    // configures one. (One bot each here; 41 makes it several.)
    Migration {
        version: 32,
        name: "voice bots",
        compatible_from: 27,
        sql: include_str!("../migrations/0032_voice_bots.sql"),
    },
    // Expanding: it adds the one table a call's transcript and its summary live in. A release that knows
    // nothing of it writes none and reads none, and a call's own record is untouched either way.
    Migration {
        version: 33,
        name: "call transcripts",
        compatible_from: 27,
        sql: include_str!("../migrations/0033_call_transcripts.sql"),
    },
    // Expanding: it only adds the two tables a flow's block claims and an organisation's catch-all live
    // in. A release that knows nothing of them claims neither, which is the state every flow is in until
    // somebody claims one, and it keeps routing every number named outright exactly as before.
    Migration {
        version: 34,
        name: "number blocks",
        compatible_from: 27,
        sql: include_str!("../migrations/0034_number_blocks.sql"),
    },
    // Expanding: it only adds the two tables an operator's way into an organisation lives in. A release
    // that knows nothing of them issues no link and reads no session, so nobody enters an organisation
    // that way and everything else is unchanged. `compatible_from` stays at 27 for the same reason as 28.
    Migration {
        version: 35,
        name: "operator views",
        compatible_from: 27,
        sql: include_str!("../migrations/0035_operator_views.sql"),
    },
    // Expanding: it only adds the invites that bring in another operator. A release that knows nothing
    // of them issues none and never removes an operator, so it goes on exactly as before. `compatible_from`
    // stays at 27 for the same reason as 28.
    Migration {
        version: 36,
        name: "operator invites",
        compatible_from: 27,
        sql: include_str!("../migrations/0036_operator_invites.sql"),
    },
    // Contracting, though it only adds: a release that knows nothing of roles treats every account as an
    // administrator, so a member signing in to one would reach everything the role keeps from them. Every
    // running instance must be at this schema or newer first, as for 13.
    Migration {
        version: 37,
        name: "organisation roles",
        compatible_from: 37,
        sql: include_str!("../migrations/0037_organisation_roles.sql"),
    },
    // Expanding: it only adds the table the SMTP server mail leaves through is kept in. A release that
    // knows nothing of it sends no mail, which is what every release before it did. `compatible_from`
    // stays at 37, which 37 raised it to and which it may not go below.
    Migration {
        version: 38,
        name: "mail transports",
        compatible_from: 37,
        sql: include_str!("../migrations/0038_mail_transports.sql"),
    },
    // Expanding: a shared mailbox's members and a call's calling extension only widen what a member is
    // shown. A release that knows nothing of them grants no shared mailbox and records no calling
    // extension, so its members see less and never more.
    Migration {
        version: 39,
        name: "member calls and mailboxes",
        compatible_from: 37,
        sql: include_str!("../migrations/0039_member_calls_and_mailboxes.sql"),
    },
    // Expanding: a mailbox's email setting and the outbox of messages still to be emailed. A release that
    // knows nothing of them leaves every mailbox off and queues nothing, which is what it did before.
    Migration {
        version: 40,
        name: "voicemail email",
        compatible_from: 37,
        sql: include_str!("../migrations/0040_voicemail_email.sql"),
    },
    // Contracting: an organisation may have several voice bots, so `voice_bots.tenant_id` stops being
    // unique. A release that knows nothing of that writes a bot with `ON CONFLICT (tenant_id)`, which
    // then matches no constraint and fails, and reads one with `query_opt` by organisation, which errors
    // on a second row. So every running instance must be at schema 41 or newer first.
    Migration {
        version: 41,
        name: "named voice bots",
        compatible_from: 41,
        sql: include_str!("../migrations/0041_named_voice_bots.sql"),
    },
    Migration {
        version: 42,
        name: "hosted voice bots",
        // Contracting: `endpoint` becomes nullable, and an older release reads it as a non-null string.
        compatible_from: 42,
        sql: include_str!("../migrations/0042_hosted_voice_bots.sql"),
    },
    Migration {
        version: 43,
        name: "trunk media",
        // Expanding: one column with a default. An older release's SELECT names its own columns and
        // never reads it, and its INSERT names no `media`, which the default fills — held against the
        // database by `a_release_that_names_no_media_still_inserts_a_trunk` rather than asserted here.
        compatible_from: 42,
        sql: include_str!("../migrations/0043_trunk_media.sql"),
    },
    Migration {
        version: 44,
        name: "feature codes",
        // Expanding: one new table an older release never reads, and one unique key on `toggles` that
        // its own primary key already implies. Deliberately NOT a third `audit_log` actor kind, which
        // would have been contracting — the migration's own note argues why, and why the call log is
        // already the record of who dialled a code rather than something this needs to add.
        compatible_from: 42,
        sql: include_str!("../migrations/0044_feature_codes.sql"),
    },
    Migration {
        version: 45,
        name: "transcribers",
        // Expanding: two new tables and nothing touched. An older release writes no row in either and
        // reads neither, so it transcribes nothing — which is what every release before this one did.
        // `compatible_from` stays at 42.
        compatible_from: 42,
        sql: include_str!("../migrations/0045_transcribers.sql"),
    },
    Migration {
        version: 46,
        name: "call recordings",
        // Expanding: one new table and nothing else. An older release records no calls and reads none,
        // which is the state every call before this release is in, and no statement it issues names
        // this table.
        compatible_from: 42,
        sql: include_str!("../migrations/0046_call_recordings.sql"),
    },
    Migration {
        version: 47,
        name: "hosted transcribers",
        // **Contracting, for the same reason 0042 was.** It makes `transcribers.endpoint` nullable, and
        // the release before it reads that column as a non-null string twice: once showing the
        // organisation's transcriber (`transcribers::from_row`) and once on the path that starts a
        // transcription (`transcribers::endpoint`). So an older instance meeting a hosted transcriber
        // fails on the row rather than ignoring it.
        compatible_from: 47,
        sql: include_str!("../migrations/0047_hosted_transcribers.sql"),
    },
    Migration {
        version: 48,
        name: "flow copilot",
        // Expanding: it widens one CHECK and touches no row. An older release reads every existing model
        // exactly as before, and the rows it cannot read are ones it could never have created.
        //
        // `compatible_from` carries the previous migration's value, which is **47** rather than the 42
        // this entry had while it sat on top of 46: 47 is contracting, so once it is applied the oldest
        // release that still runs is 47's, and applying this one does not make an older one work again.
        // Nothing would have caught 42 here — `check_list` only requires `compatible_from <= version` —
        // and the start-up gate reads every applied row's own value, so an instance older than 47 stays
        // refused either way. It would simply have been a false statement about this migration.
        compatible_from: 47,
        sql: include_str!("../migrations/0048_flow_copilot.sql"),
    },
    // Expanding: it only adds the deployment's brand, which no older release reads.
    Migration {
        version: 49,
        name: "branding",
        compatible_from: 47,
        sql: include_str!("../migrations/0049_branding.sql"),
    },
    // Expanding: a nullable column for the brand's dark accent, which an older release neither reads nor
    // writes.
    Migration {
        version: 50,
        name: "brand dark accent",
        compatible_from: 47,
        sql: include_str!("../migrations/0050_brand_dark_accent.sql"),
    },
    // Expanding: a table of the brand's files, the mark copied into it, and three settings with defaults.
    // An older release reads neither, and keeps reading the mark columns this leaves in place.
    Migration {
        version: 51,
        name: "brand assets",
        compatible_from: 47,
        sql: include_str!("../migrations/0051_brand_assets.sql"),
    },
    // Expanding: three nullable columns naming a language, which no older release reads.
    Migration {
        version: 52,
        name: "locales",
        compatible_from: 47,
        sql: include_str!("../migrations/0052_locales.sql"),
    },
    // Expanding: a table binding an extension to an IMS public identity, and a nullable IMS domain on the
    // organisation. An older release reads neither and serves no call as an IMS line.
    Migration {
        version: 53,
        name: "ims lines",
        compatible_from: 47,
        sql: include_str!("../migrations/0053_ims_lines.sql"),
    },
    // Expanding: the theme a brand's pages open in for a reader who has not chosen one, defaulting to the
    // system's, which is what an older release serves every page in.
    Migration {
        version: 54,
        name: "brand default theme",
        compatible_from: 47,
        sql: include_str!("../migrations/0054_brand_default_theme.sql"),
    },
    // Expanding: a one-row table for the voice bot the operator provides to every organisation, which no
    // older release reads; such a release sends that call to the block's unavailable port, as it always did.
    Migration {
        version: 55,
        name: "deployment voice bot",
        compatible_from: 47,
        sql: include_str!("../migrations/0055_deployment_voice_bot.sql"),
    },
    // Expanding: a column with a default on the operator's bot, which an older release neither reads nor
    // writes; such a release creates organisations without a flow, as it always did.
    Migration {
        version: 56,
        name: "default flow for new organisations",
        compatible_from: 47,
        sql: include_str!("../migrations/0056_default_flow_for_new_organisations.sql"),
    },
    // Expanding: a nullable, unique external reference on an organisation and a defaulted `context` on both
    // kinds of voice bot. An older release reads none of them, and a bot it writes keeps `none`.
    Migration {
        version: 57,
        name: "voice bot context",
        compatible_from: 47,
        sql: include_str!("../migrations/0057_voice_bot_context.sql"),
    },
    // Expanding: a table of the IMS registration state of an IMS line's devices, which no older release
    // reads. An older release answers no third-party REGISTER and shows no IMS registration state.
    Migration {
        version: 58,
        name: "ims registrations",
        compatible_from: 47,
        sql: include_str!("../migrations/0058_ims_registrations.sql"),
    },
    // Expanding: a table of operator tokens and two nullable columns on the audit log naming the token a
    // change was made with. An older release reads neither, accepts no operator token, and still reads
    // every entry, whose actor kind is the operator's as before.
    Migration {
        version: 59,
        name: "operator tokens",
        compatible_from: 47,
        sql: include_str!("../migrations/0059_operator_tokens.sql"),
    },
    // Expanding: a nullable language on an organisation's invite, which an older release neither reads nor
    // writes; such a release accepts the invite and leaves the administrator's language unchosen.
    Migration {
        version: 60,
        name: "invite locale",
        compatible_from: 47,
        sql: include_str!("../migrations/0060_invite_locale.sql"),
    },
    Migration {
        version: 61,
        name: "originated calls",
        // **Contracting.** It widens the CHECK on a token's scopes, and the release before it reads a
        // token's scopes into a closed enum that refuses one it does not know. Once a token carries
        // `calls:originate`, an older instance cannot list any of that organisation's tokens: the whole list
        // fails, not only that token's row. Proven by
        // `a_scope_a_release_does_not_know_fails_its_organisations_whole_token_list`.
        compatible_from: 61,
        sql: include_str!("../migrations/0061_originated_calls.sql"),
    },
    Migration {
        version: 62,
        name: "pick up codes",
        // **Contracting.** It widens `feature_codes.action` to admit `pick_up`, and the release before
        // this one reads that column through `feature_codes::from_row`, which turns a kind it does not
        // know into `Error::Corrupt` rather than skipping the row. One such row therefore stops an older
        // release rendering the organisation's feature-code list at all. Migration 0044's own comment
        // makes that exact argument about `audit_log`'s `actor_kind` and declines to widen it for that
        // reason, so the same verdict is taken here. The file itself says why that differs from how 48
        // classified the same shape, and why the stricter reading is the safe one.
        compatible_from: 62,
        sql: include_str!("../migrations/0062_pick_up_codes.sql"),
    },
    // Expanding: a node id on each instance, defaulted for the rows an older release writes, and the
    // leader lease, which an older release never reads. Its sweeps keep their advisory locks meanwhile,
    // which at worst runs an idempotent delete once on each side. `compatible_from` carries 62's value.
    Migration {
        version: 63,
        name: "node membership",
        compatible_from: 62,
        sql: include_str!("../migrations/0063_node_membership.sql"),
    },
    Migration {
        version: 64,
        name: "organisation disabled",
        // Expanding: a nullable column an older release neither reads nor writes, so it carries 62's
        // `compatible_from`. **But such a release serves a disabled organisation as if it were enabled**
        // (calls, sign-in, tokens), because it knows nothing of disabling: that is the rollback hazard the
        // CHANGELOG states, not a schema incompatibility.
        compatible_from: 62,
        sql: include_str!("../migrations/0064_organisation_disabled.sql"),
    },
    // Expanding: a table and a nullable column an older release neither reads nor writes. Such a release
    // stores every registration push as it arrives, as it always did.
    Migration {
        version: 65,
        name: "registration order",
        compatible_from: 62,
        sql: include_str!("../migrations/0065_registration_order.sql"),
    },
    // Expanding: a nullable, unique Teams subdomain label on an organisation and a table binding an extension
    // to a Teams user's number, neither of which an older release reads. An older release serves no Teams
    // call. It carries 62, as 63-65 do, from the contracting migration 62: nothing older than 62 may run against
    // this schema in any case.
    Migration {
        version: 66,
        name: "teams",
        compatible_from: 62,
        sql: include_str!("../migrations/0066_teams.sql"),
    },
    Migration {
        version: 67,
        name: "registrations on the rail",
        // **Contracting.** The trunk registration key gains the node, and the release before this one
        // upserts it with `ON CONFLICT (tenant_id, trunk_id)`, which then names no unique key, and inserts
        // a binding with no node, which is refused. So an older release could no longer record either.
        compatible_from: 67,
        sql: include_str!("../migrations/0067_registrations_on_the_rail.sql"),
    },
    // Expanding: two tables recording which SIP credentials changed, which an older release neither reads
    // nor writes. It carries 67 from the contracting migration before it.
    Migration {
        version: 68,
        name: "credential changes",
        compatible_from: 67,
        sql: include_str!("../migrations/0068_credential_changes.sql"),
    },
    // Expanding: nullable ownership columns on `trunks` and two defaulted ones on `instances`, none of which
    // an older release reads. Such a release keeps serving its siphon-sip every registering trunk, so beside
    // a newer node a trunk may be registered from both until it stops. It carries 67, as 68 does, from the
    // contracting migration 67.
    Migration {
        version: 69,
        name: "trunk ownership",
        compatible_from: 67,
        sql: include_str!("../migrations/0069_trunk_ownership.sql"),
    },
    // Expanding: an organisation's voice bot's plain-ws CHECK widens from loopback to an address written out
    // in a private range. An older release reads such a row as any other and refuses to save one, as it
    // always did. It carries 67 from the contracting migration 67.
    Migration {
        version: 70,
        name: "voice bot private networks",
        compatible_from: 67,
        sql: include_str!("../migrations/0070_voice_bot_private_networks.sql"),
    },
    // Expanding: a defaulted column on the operator's bot, which an older release neither selects nor writes.
    // Such a release does not enforce it: organisations add and use their own bots, as they always did. It
    // carries 67 from the contracting migration 67.
    Migration {
        version: 71,
        name: "organisations may add bots",
        compatible_from: 67,
        sql: include_str!("../migrations/0071_organisations_may_add_bots.sql"),
    },
    // Expanding: a new table of an organisation's own address rules, which an older release neither reads
    // nor writes, so it enforces none of them. It carries 67 from the contracting migration 67.
    Migration {
        version: 72,
        name: "tenant access rules",
        compatible_from: 67,
        sql: include_str!("../migrations/0072_tenant_access_rules.sql"),
    },
    // Expanding: a defaulted column on `trunks`, which an older release neither selects nor writes. Such a
    // release places every call out from its own node, as it always did. It carries 67 from the contracting
    // migration 67.
    Migration {
        version: 73,
        name: "outbound via owner",
        compatible_from: 67,
        sql: include_str!("../migrations/0073_outbound_via_owner.sql"),
    },
    // Expanding: a defaulted column on both bot tables, which an older release neither selects nor writes.
    // Such a release answers every bot under the `engine_turns` profiles, as it always did. It carries 79
    // from the contracting migration 79.
    Migration {
        version: 74,
        name: "voice bot media",
        compatible_from: 67,
        sql: include_str!("../migrations/0074_voice_bot_media.sql"),
    },
    // Expanding: a new table of the operator's country and network rules, which an older release neither reads
    // nor writes, so it enforces none of them. It carries 67 from the contracting migration 67.
    Migration {
        version: 75,
        name: "geo rules",
        compatible_from: 67,
        sql: include_str!("../migrations/0075_geo_rules.sql"),
    },
    // Expanding: a new table of the operator's address rules for the TLS proxy, which an older release
    // neither reads nor writes, so it renders none of them. It carries 67 from the contracting migration 67.
    Migration {
        version: 76,
        name: "proxy address rules",
        compatible_from: 67,
        sql: include_str!("../migrations/0076_proxy_address_rules.sql"),
    },
    // Expanding: a new table of the operator's per-address rate limit for the TLS proxy, which an older
    // release neither reads nor writes, so it renders no limit. It carries 67 from the contracting migration 67.
    Migration {
        version: 77,
        name: "proxy rate limit",
        compatible_from: 67,
        sql: include_str!("../migrations/0077_proxy_rate_limit.sql"),
    },
    // Expanding: an id, a source, a format and a channel count on every recording, each with a default an
    // older release's insert satisfies and none of which it reads. It carries 67 from the contracting
    // migration 67.
    Migration {
        version: 78,
        name: "recordings across calls",
        compatible_from: 67,
        sql: include_str!("../migrations/0078_recordings_across_calls.sql"),
    },
    // Contracting: the `recordings:read` token scope. An older release reads a token's scopes into a
    // closed enum, so one token with the new scope fails its whole token list, as 61's scope did.
    Migration {
        version: 79,
        name: "recordings read scope",
        compatible_from: 79,
        sql: include_str!("../migrations/0079_recordings_read_scope.sql"),
    },
    // Expanding: a new table of the deployment's wildcard certificate for the TLS proxy, which an older
    // release neither reads nor writes, so it renders no wildcard site. It carries 79 from the contracting
    // migration 79.
    Migration {
        version: 80,
        name: "proxy wildcard certificate",
        compatible_from: 79,
        sql: include_str!("../migrations/0080_proxy_wildcard_certificate.sql"),
    },
    // Expanding: two new tables of an organisation's transfer destinations and the operator's policy on any
    // number, and a defaulted column on `tenants`, none of which an older release reads or writes. Such a
    // release tells a voice bot no destinations. It carries 79 from the contracting migration 79.
    Migration {
        version: 81,
        name: "transfer destinations",
        compatible_from: 79,
        sql: include_str!("../migrations/0081_transfer_destinations.sql"),
    },
    // Expanding: a nullable column on `tenants` naming the prompt a caller hears while a voice bot consults a
    // destination, which an older release neither reads nor writes; such a release refuses a warm transfer
    // and plays nothing. It carries 79 from the contracting migration 79.
    Migration {
        version: 82,
        name: "transfer hold prompt",
        compatible_from: 79,
        sql: include_str!("../migrations/0082_transfer_hold_prompt.sql"),
    },
    // Contracting: `audit_log.actor_kind` admits `voice_bot`, for the audit row of a voice bot's transfer.
    // An older release reads the kind into a closed enum that turns one it does not know into
    // `Error::Corrupt`, so one such row fails its whole audit page: the reason 0044 declined to widen it.
    Migration {
        version: 83,
        name: "voice bot audit",
        compatible_from: 83,
        sql: include_str!("../migrations/0083_voice_bot_audit.sql"),
    },
    // Expanding: a defaulted `audio` column on both bot tables, which an older release neither selects nor
    // writes. Such a release hands every bot over with no per-call settings, as it always did. It carries 83
    // from the contracting migration 83.
    Migration {
        version: 84,
        name: "voice bot audio",
        compatible_from: 83,
        sql: include_str!("../migrations/0084_voice_bot_audio.sql"),
    },
    // Contracting: `trunks.port` may be NULL, and the release before this reads it as a bare `i32`, which
    // fails on NULL. `compatible_from` is therefore 85.
    Migration {
        version: 85,
        name: "trunk port optional",
        compatible_from: 85,
        sql: include_str!("../migrations/0085_trunk_port_optional.sql"),
    },
    // Expanding: it only adds nullable columns to `calls`, so a release that knows nothing about them keeps
    // reading and writing the table as it did. `compatible_from` stays at 85.
    Migration {
        version: 86,
        name: "call facts",
        compatible_from: 85,
        sql: include_str!("../migrations/0086_call_facts.sql"),
    },
    // Expanding: it only adds tables (the receiver settings and the upload outbox), which a release that
    // knows nothing about them neither reads nor writes. `compatible_from` stays at 85.
    Migration {
        version: 87,
        name: "recording delivery",
        compatible_from: 85,
        sql: include_str!("../migrations/0087_recording_delivery.sql"),
    },
    // Expanding: it only adds a table, which a release that knows nothing about it neither reads nor
    // writes. `compatible_from` stays at 85.
    Migration {
        version: 88,
        name: "announcement endpoints",
        compatible_from: 85,
        sql: include_str!("../migrations/0088_announcement_endpoints.sql"),
    },
    // Expanding: it only adds nullable columns (a bot's prepare URL and instance domain) that a release
    // which knows nothing about them neither reads nor writes. `compatible_from` stays at 85.
    Migration {
        version: 89,
        name: "voice bot prepare",
        compatible_from: 85,
        sql: include_str!("../migrations/0089_voice_bot_prepare.sql"),
    },
    // Contracting: it drops `bearer_token`, which the release before it selects on every read of the
    // table, and adds the nullable `signing_secret` that replaces it. `compatible_from` rises to 90.
    Migration {
        version: 90,
        name: "announcement signing",
        compatible_from: 90,
        sql: include_str!("../migrations/0090_announcement_signing.sql"),
    },
    // Expanding: it only adds a table (the announcement endpoint the operator provides for every
    // organisation) that a release which knows nothing about it never reads. `compatible_from` stays at 90.
    Migration {
        version: 91,
        name: "deployment announcement endpoint",
        compatible_from: 90,
        sql: include_str!("../migrations/0091_deployment_announcement_endpoint.sql"),
    },
    // Expanding: it only adds a defaulted column, which a release that does not know it never reads or
    // writes. `compatible_from` stays at 90.
    Migration {
        version: 92,
        name: "trunk carries extensions",
        compatible_from: 90,
        sql: include_str!("../migrations/0092_trunk_carries_extensions.sql"),
    },
    // Expanding: it only adds a nullable column, which a release that does not know it never reads or
    // writes. `compatible_from` stays at 90.
    Migration {
        version: 93,
        name: "extension outbound caller id",
        compatible_from: 90,
        sql: include_str!("../migrations/0093_extension_outbound_caller_id.sql"),
    },
    // Expanding: it only adds a nullable column, which a release that does not know it never reads or
    // writes. `compatible_from` stays at 90.
    Migration {
        version: 94,
        name: "extension outbound flow",
        compatible_from: 90,
        sql: include_str!("../migrations/0094_extension_outbound_flow.sql"),
    },
    // Expanding: two defaulted columns and a view of unchanged shape. `compatible_from` stays at 90.
    Migration {
        version: 95,
        name: "extension registration",
        compatible_from: 90,
        sql: include_str!("../migrations/0095_extension_registration.sql"),
    },
    // Expanding: it only adds defaulted or nullable columns, which a release that does not know them never
    // reads or writes. `compatible_from` stays at 90.
    Migration {
        version: 96,
        name: "extension call handling",
        compatible_from: 90,
        sql: include_str!("../migrations/0096_extension_call_handling.sql"),
    },
    Migration {
        version: 97,
        name: "call handling codes",
        // **Contracting**, for the reason 62 is: it widens `feature_codes.action`, which the release before
        // reads through `feature_codes::from_row`, and that turns a kind it does not know into
        // `Error::Corrupt`. One `forward` row would stop an older release listing the organisation's
        // feature codes at all. It follows 62's verdict rather than reaching a different one.
        compatible_from: 97,
        sql: include_str!("../migrations/0097_call_handling_codes.sql"),
    },
    // Expanding: it only adds tables (permission groups and their members), which a release that knows
    // nothing about them neither reads nor writes, so its members hold no more than they did.
    // `compatible_from` stays at 97.
    Migration {
        version: 98,
        name: "permission groups",
        compatible_from: 97,
        sql: include_str!("../migrations/0098_permission_groups.sql"),
    },
    // Contracting: `users.password_hash` may be NULL, for an account an identity provider made, and the
    // release before this reads it as a bare `String`, which fails on NULL in the password sign-in and in the
    // checks that prove a password; and it knows nothing of an organisation that allows its provider only.
    // `compatible_from` is therefore 99.
    Migration {
        version: 99,
        name: "identity providers",
        compatible_from: 99,
        sql: include_str!("../migrations/0099_identity_providers.sql"),
    },
    // Contracting: `identity_providers.methods` is dropped for three booleans, the release before this selects
    // it and cannot represent a passkey with the provider and no password. `compatible_from` is therefore 100.
    Migration {
        version: 100,
        name: "sign-in switches",
        compatible_from: 100,
        sql: include_str!("../migrations/0100_sign_in_switches.sql"),
    },
    // Expanding: a nullable column on the sign-in ceremonies for who started a link, and a new table of
    // the verified results waiting to be completed by that user. An older release ignores both. It carries
    // 100 from the contracting migration 100.
    Migration {
        version: 101,
        name: "link identity provider",
        compatible_from: 100,
        sql: include_str!("../migrations/0101_link_identity_provider.sql"),
    },
    // Contracting: the `recordings` permission section, written into every group that held `calls`. An older
    // release reads a group's sections into a closed enum, so a stored `recordings` fails the read.
    Migration {
        version: 102,
        name: "recordings section",
        compatible_from: 102,
        sql: include_str!("../migrations/0102_recordings_section.sql"),
    },
    // Expanding: a new table and a nullable column, which a release that does not know them neither reads
    // nor writes (its flows keep claiming numbers; the list is only enforced by the release that has it).
    // `compatible_from` stays at 102.
    Migration {
        version: 103,
        name: "organisation numbers",
        compatible_from: 102,
        sql: include_str!("../migrations/0103_organisation_numbers.sql"),
    },
    // Contracting: an operator token's scopes gain the trunk scopes (and those of the extensions, numbers and
    // default flow that follow). The release before this reads a token's scopes into a closed enum that
    // refuses a value it does not know, and fails the operator's whole token list on one such row.
    // `compatible_from` is therefore 104.
    Migration {
        version: 104,
        name: "operator provisioning scopes",
        compatible_from: 104,
        sql: include_str!("../migrations/0104_operator_provisioning_scopes.sql"),
    },
    // Expanding: the claims are rewritten to the spelling the release before already finds (it tries both
    // spellings of a number), and a unique index over that spelling is added, which the release before can
    // only trip by claiming a number twice, answered there as a claim lost to a race. `compatible_from`
    // stays at the migration before's.
    Migration {
        version: 105,
        name: "flow number canonical",
        compatible_from: 104,
        sql: include_str!("../migrations/0105_flow_number_canonical.sql"),
    },
    // Contracting: a release before this one looks for its tables in `public`, and for its bookkeeping
    // there, which this moves into `siphon_pbx`. What it leaves in `public` (a view over the bookkeeping)
    // makes such a release refuse to start rather than build an empty database beside the real one, and
    // the runner holds this migration back while one is running, so `compatible_from` is 106.
    Migration {
        version: 106,
        name: "siphon_pbx schema",
        compatible_from: 106,
        sql: include_str!("../migrations/0106_siphon_pbx_schema.sql"),
    },
    // Expanding: new tables for SIPREC recording sources, which a release that knows nothing of them neither
    // reads nor writes. `compatible_from` stays at 106.
    Migration {
        version: 107,
        name: "siprec sources",
        compatible_from: 106,
        sql: include_str!("../migrations/0107_siprec_sources.sql"),
    },
    // Expanding: a nullable column on `calls` for a SIPREC session's metadata, which a release that knows
    // nothing of it neither reads nor writes. `compatible_from` stays at 106.
    Migration {
        version: 108,
        name: "siprec calls",
        compatible_from: 106,
        sql: include_str!("../migrations/0108_siprec_calls.sql"),
    },
    // Expanding: new tables for the retention policy and nullable hold columns on `tenants` and `calls`, which
    // a release that knows nothing of them neither reads nor writes. `compatible_from` stays at 106. An
    // older node would not honour a hold, so the API refuses a policy or hold write while one is live.
    Migration {
        version: 109,
        name: "retention",
        compatible_from: 106,
        sql: include_str!("../migrations/0109_retention.sql"),
    },
    // Expanding: an index on `audit_log (tenant_id, at)` for the retention sweep. `compatible_from` stays at 106.
    Migration {
        version: 110,
        name: "audit log retention index",
        compatible_from: 106,
        sql: include_str!("../migrations/0110_audit_log_retention_index.sql"),
    },
    // Expanding: `voicemail_messages.heard_at`, nullable, which the retention sweep ages a heard message from.
    // `compatible_from` stays at 106.
    Migration {
        version: 111,
        name: "voicemail heard at",
        compatible_from: 106,
        sql: include_str!("../migrations/0111_voicemail_heard_at.sql"),
    },
    // Expanding: `storage_measurements`, the leader's last measurement of what is stored, which the Storage page
    // and the stored-bytes gauge read. `compatible_from` stays at 106.
    Migration {
        version: 112,
        name: "storage measurements",
        compatible_from: 106,
        sql: include_str!("../migrations/0112_storage_measurements.sql"),
    },
    // Expanding: whether a new organisation starts with a recording notice and a record step, and the operator's
    // notice, as columns of the operator's voice bot. `compatible_from` stays at 106.
    Migration {
        version: 113,
        name: "record new organisations",
        compatible_from: 106,
        sql: include_str!("../migrations/0113_record_new_organisations.sql"),
    },
    // Expanding: which default flow produced a flow (a version and the hash of what was published), as two
    // nullable columns of `flows`. `compatible_from` stays at 106.
    Migration {
        version: 114,
        name: "default flow provenance",
        compatible_from: 106,
        sql: include_str!("../migrations/0114_default_flow_provenance.sql"),
    },
    // Expanding: the default-flow template, a snapshot of one organisation's live flow that every default flow is
    // made from while it is set, as a new single-row table. `compatible_from` stays at 106.
    Migration {
        version: 115,
        name: "default flow template",
        compatible_from: 106,
        sql: include_str!("../migrations/0115_default_flow_template.sql"),
    },
    // Expanding: an organisation's translator, the one the operator provides and whether organisations may add
    // their own, as two new tables, and a person's spoken language as a nullable column of `users`. Nothing
    // translates a call yet. `compatible_from` stays at 106.
    Migration {
        version: 116,
        name: "translators",
        compatible_from: 106,
        sql: include_str!("../migrations/0116_translators.sql"),
    },
    // Expanding: the URI an organisation's IMS core takes a conference factory request at, as a nullable column
    // of `tenants`. A call to it is continued to the core unchanged. `compatible_from` stays at 106.
    Migration {
        version: 117,
        name: "conference factory",
        compatible_from: 106,
        sql: include_str!("../migrations/0117_conference_factory.sql"),
    },
    // Expanding: what an XCAP client wrote for an IMS line's diversion rules (ids, targets as written, deactivated
    // rules) as two new tables that only shape a GET, and the no-answer time widened to 180 seconds. `compatible_from`
    // stays at 106.
    Migration {
        version: 118,
        name: "simservs rules",
        compatible_from: 106,
        sql: include_str!("../migrations/0118_simservs_rules.sql"),
    },
    // Expanding: whether an extension withholds its caller ID by default (TS 24.607 OIR), a new boolean column
    // of `extensions` defaulting to false. `compatible_from` stays at 106.
    Migration {
        version: 119,
        name: "extension withhold caller id",
        compatible_from: 106,
        sql: include_str!("../migrations/0119_extension_withhold_caller_id.sql"),
    },
    // Expanding: whether an extension rejects anonymous callers (TS 24.611 ACR), a new boolean column of
    // `extensions` defaulting to false, and a table of what an XCAP client wrote for its rule that nothing older
    // reads. `compatible_from` stays at 106.
    Migration {
        version: 120,
        name: "extension reject anonymous",
        compatible_from: 106,
        sql: include_str!("../migrations/0120_extension_reject_anonymous.sql"),
    },
    // Expanding: the TURN URIs each node's relay is reached at, a new nullable column of `instances` written
    // with the heartbeat. `compatible_from` stays at 106.
    Migration {
        version: 121,
        name: "instance turn uris",
        compatible_from: 106,
        sql: include_str!("../migrations/0121_instance_turn_uris.sql"),
    },
    Migration {
        version: 122,
        name: "web call tokens",
        // **Contracting.** It widens the scopes CHECK of both token kinds, and the release before it reads a
        // token's scopes into a closed enum that refuses one it does not know, so one token carrying
        // `calls:web` fails the whole token list of its organisation (or the operator's) on an older
        // instance. The rest is new tables and two nullable columns of `calls` that nothing older reads.
        compatible_from: 122,
        sql: include_str!("../migrations/0122_web_call_tokens.sql"),
    },
    // Expanding: the origins an organisation allows to open WebSocket SIP, a new table nothing older reads.
    // `compatible_from` stays at 122.
    Migration {
        version: 123,
        name: "websocket origins",
        compatible_from: 122,
        sql: include_str!("../migrations/0123_websocket_origins.sql"),
    },
    // Expanding: the instance (process) that spent a web-call token, a new nullable column nothing older reads.
    // `compatible_from` stays at 122.
    Migration {
        version: 124,
        name: "web call instance",
        compatible_from: 122,
        sql: include_str!("../migrations/0124_web_call_instance.sql"),
    },
    Migration {
        version: 125,
        name: "operator bot scope",
        // **Contracting.** It widens the operator token scopes CHECK, and the release before it reads a
        // token's scopes into a closed enum that refuses one it does not know.
        compatible_from: 125,
        sql: include_str!("../migrations/0125_operator_bot_scope.sql"),
    },
    // Expanding: the sessions that name a translated call to its translator, and what the call record keeps of the
    // translation. A new table and two nullable columns nothing older reads. `compatible_from` stays at 125.
    Migration {
        version: 126,
        name: "translation sessions",
        compatible_from: 125,
        sql: include_str!("../migrations/0126_translation_sessions.sql"),
    },
    Migration {
        version: 127,
        name: "translate scope",
        // **Contracting.** It widens the API token scopes CHECK, and the release before it reads a token's scopes
        // into a closed enum that refuses one it does not know.
        compatible_from: 127,
        sql: include_str!("../migrations/0127_translate_scope.sql"),
    },
    // Expanding: the address of the recording client of a SIPREC session, a new nullable column nothing older
    // reads. `compatible_from` stays at 127.
    Migration {
        version: 128,
        name: "siprec source",
        compatible_from: 127,
        sql: include_str!("../migrations/0128_siprec_source.sql"),
    },
    // Expanding: the caps on translated calls and the slot a translated call's session holds. Two new tables
    // and three nullable columns nothing older reads. `compatible_from` stays at 127, where 0127 and 0128 left it.
    Migration {
        version: 129,
        name: "translation limits",
        compatible_from: 127,
        sql: include_str!("../migrations/0129_translation_limits.sql"),
    },
    // Expanding: a trunk's optional outbound proxy, one nullable column nothing older reads. `compatible_from`
    // stays at 127.
    Migration {
        version: 130,
        name: "trunk proxy",
        compatible_from: 127,
        sql: include_str!("../migrations/0130_trunk_proxy.sql"),
    },
    // Expanding: a trunk's optional registration number, one nullable column nothing older reads.
    // `compatible_from` stays at 127.
    Migration {
        version: 131,
        name: "trunk registration number",
        compatible_from: 127,
        sql: include_str!("../migrations/0131_trunk_registration_user.sql"),
    },
    // Expanding: the participant number that selected the organisation of a SIPREC session, a new nullable
    // column nothing older reads. `compatible_from` stays at 127.
    Migration {
        version: 132,
        name: "siprec selected by",
        compatible_from: 127,
        sql: include_str!("../migrations/0132_siprec_selected_by.sql"),
    },
    // Expanding: the SIP status and reason a call ended with, two nullable columns nothing older reads.
    // `compatible_from` stays at 127.
    Migration {
        version: 133,
        name: "call hangup cause",
        compatible_from: 127,
        sql: include_str!("../migrations/0133_call_hangup_cause.sql"),
    },
    // Expanding: a nullable `calls.linked_call_id`, `internal` added to the direction CHECK (only this release
    // writes it) and a defaulted `call_legs.kind`. `compatible_from` stays at 127.
    Migration {
        version: 134,
        name: "call linked and internal",
        compatible_from: 127,
        sql: include_str!("../migrations/0134_call_linked_and_internal.sql"),
    },
    Migration {
        version: 135,
        name: "call leg kind",
        compatible_from: 127,
        sql: include_str!("../migrations/0135_call_leg_kind.sql"),
    },
    // Expanding: new tables for the frozen call detail record and its queue. `compatible_from` stays at 127.
    Migration {
        version: 136,
        name: "cdrs",
        compatible_from: 127,
        sql: include_str!("../migrations/0136_cdrs.sql"),
    },
    Migration {
        version: 137,
        name: "cdr outbox",
        compatible_from: 127,
        sql: include_str!("../migrations/0137_cdr_outbox.sql"),
    },
    // Expanding: `cdrs` joins the retention kinds both CHECKs list. `compatible_from` stays at 127.
    Migration {
        version: 138,
        name: "retention cdrs",
        compatible_from: 127,
        sql: include_str!("../migrations/0138_retention_cdrs.sql"),
    },
    // Expanding: new tables for the CDR receivers and their queue. `compatible_from` stays at 127.
    Migration {
        version: 139,
        name: "cdr delivery",
        compatible_from: 127,
        sql: include_str!("../migrations/0139_cdr_delivery.sql"),
    },
    Migration {
        version: 140,
        name: "cdrs read scope",
        // **Contracting.** It widens both token scopes CHECKs, and the release before it reads a token's scopes
        // into a closed enum that refuses one it does not know.
        compatible_from: 140,
        sql: include_str!("../migrations/0140_cdrs_read_scope.sql"),
    },
    Migration {
        version: 141,
        name: "cdr sequence order",
        // **Contracting**, though only in the strict sense: it drops `cdrs.xid`, which no release before the
        // one that has 0136 to 0140 can read or write, since `cdrs` itself is new in this series and none of it
        // has been released. So its `compatible_from` is its own number, the same as the migration before it.
        compatible_from: 141,
        sql: include_str!("../migrations/0141_cdr_sequence_order.sql"),
    },
    Migration {
        version: 142,
        name: "carrier network approvals",
        // Expanding: a new table an older release never reads, so it exempts every trunk network as before.
        compatible_from: 141,
        sql: include_str!("../migrations/0142_carrier_network_approvals.sql"),
    },
    Migration {
        version: 143,
        name: "require second factor",
        // Expanding: columns with defaults and a new table an older release never reads, so it requires
        // nothing, as it never did.
        compatible_from: 141,
        sql: include_str!("../migrations/0143_require_second_factor.sql"),
    },
    Migration {
        version: 144,
        name: "account lockout",
        // Expanding: new tables an older release never reads and columns with defaults, so it locks
        // nothing and ends nothing, as it never did.
        compatible_from: 141,
        sql: include_str!("../migrations/0144_account_lockout.sql"),
    },
    Migration {
        version: 145,
        name: "prompts scopes",
        // **Contracting.** It widens both token scopes CHECKs, and the release before it reads a token's scopes
        // into a closed enum that refuses one it does not know.
        compatible_from: 145,
        sql: include_str!("../migrations/0145_prompts_scopes.sql"),
    },
    Migration {
        version: 146,
        name: "transfer silent hold",
        // **Expanding.** A defaulted column the release before it neither reads nor writes.
        compatible_from: 145,
        sql: include_str!("../migrations/0146_transfer_silent_hold.sql"),
    },
    Migration {
        version: 147,
        name: "voice bot instance network",
        // **Expanding.** A defaulted column the release before it neither reads nor writes.
        compatible_from: 145,
        sql: include_str!("../migrations/0147_voice_bot_instance_network.sql"),
    },
    Migration {
        version: 148,
        name: "operator placed calls",
        // **Contracting.** It widens the operator token scopes CHECK, and the release before it reads a
        // token's scopes into a closed enum that refuses one it does not know. The new `calls` column is
        // defaulted and unread by that release.
        compatible_from: 148,
        sql: include_str!("../migrations/0148_operator_placed_calls.sql"),
    },
    Migration {
        version: 149,
        name: "placed call external ref",
        // **Expanding.** A nullable column the release before it neither reads nor writes.
        compatible_from: 148,
        sql: include_str!("../migrations/0149_placed_call_external_ref.sql"),
    },
    Migration {
        version: 150,
        name: "transfer destination caller id",
        // **Expanding.** A nullable column the release before it neither reads nor writes.
        compatible_from: 149,
        sql: include_str!("../migrations/0150_transfer_destination_caller_id.sql"),
    },
    Migration {
        version: 151,
        name: "call leg presented caller",
        // **Expanding.** A nullable column the release before it neither reads nor writes.
        compatible_from: 150,
        sql: include_str!("../migrations/0151_call_leg_presented_caller.sql"),
    },
    Migration {
        version: 152,
        name: "transfers scopes",
        // **Contracting.** The release before this reads an API token's scopes into a closed enum that refuses
        // one it does not know, so a token carrying either new scope fails its whole token list there.
        compatible_from: 152,
        sql: include_str!("../migrations/0152_transfers_scopes.sql"),
    },
    Migration {
        version: 153,
        name: "outbound via owner default",
        // **Expanding.** Switches on a flag in a column the release before it already reads and honours.
        compatible_from: 152,
        sql: include_str!("../migrations/0153_outbound_via_owner_default.sql"),
    },
    Migration {
        version: 154,
        name: "group mappings of the organisation",
        // **Expanding.** The same table and columns; only the foreign key moves from the identity provider to
        // the organisation, which the release before it never relies on.
        compatible_from: 153,
        sql: include_str!("../migrations/0154_group_mappings_of_the_organisation.sql"),
    },
    Migration {
        version: 155,
        name: "queue agent claims",
        // **Expanding.** A new table the release before it never reads.
        compatible_from: 154,
        sql: include_str!("../migrations/0155_queue_agent_claims.sql"),
    },
    Migration {
        version: 156,
        name: "oidc ceremony redirect prefix",
        // **Expanding.** A column with a default the release before it never reads; a ceremony it finishes
        // uses the redirect URI without a prefix, as it always did.
        compatible_from: 155,
        sql: include_str!("../migrations/0156_oidc_redirect_prefix.sql"),
    },
    Migration {
        version: 157,
        name: "whatsapp numbers",
        // **Expanding.** A new table the release before it never reads; it serves no WhatsApp call.
        compatible_from: 156,
        sql: include_str!("../migrations/0157_whatsapp_numbers.sql"),
    },
    // Expanding: a new table an older release does not read.
    Migration {
        version: 158,
        name: "arnacon",
        compatible_from: 157,
        sql: include_str!("../migrations/0158_arnacon.sql"),
    },
    // Expanding: a new table an older release does not read.
    Migration {
        version: 159,
        name: "app_identity_changes",
        compatible_from: 158,
        sql: include_str!("../migrations/0159_app_identity_changes.sql"),
    },
    Migration {
        version: 160,
        name: "whatsapp number password",
        // **Expanding.** A nullable column the release before it never reads; it places no call to WhatsApp.
        compatible_from: 159,
        sql: include_str!("../migrations/0160_whatsapp_number_password.sql"),
    },
    Migration {
        version: 161,
        name: "device credentials",
        // **Expanding.** A table the release before it never reads, two columns with a default or null, and
        // a view whose first four columns are as they were: the release before it selects only those.
        compatible_from: 160,
        sql: include_str!("../migrations/0161_device_credentials.sql"),
    },
    Migration {
        version: 162,
        name: "bot pools",
        // **Expanding.** Two tables the release before it never reads; a voice block that names a pool is
        // not one it can run, and a flow carrying one is refused by its validator.
        compatible_from: 161,
        sql: include_str!("../migrations/0162_bot_pools.sql"),
    },
    Migration {
        version: 163,
        name: "transfer destination breakout key",
        // **Expanding.** A nullable column the release before it never reads; a destination without a key is
        // what that release writes, and it places no queue transfer by a key.
        compatible_from: 162,
        sql: include_str!("../migrations/0163_transfer_destination_breakout_key.sql"),
    },
    Migration {
        version: 164,
        name: "queue owner leases",
        // **Expanding.** A table and a defaulted column the release before it never reads; it keeps running
        // its own engine per queue, which is why the owner model waits for every member to take part.
        compatible_from: 163,
        sql: include_str!("../migrations/0164_queue_owner_leases.sql"),
    },
    Migration {
        version: 165,
        name: "trunk call slots",
        // **Expanding.** Two nullable columns and a table the release before it never reads; it limits no
        // trunk, which is what a trunk with no limit set is.
        compatible_from: 164,
        sql: include_str!("../migrations/0165_trunk_call_slots.sql"),
    },
    Migration {
        version: 166,
        name: "queues read scope",
        // **Contracting.** The release before this reads a token's scopes into a closed enum that refuses one
        // it does not know, so a token carrying the new scope fails its whole token list there.
        compatible_from: 166,
        sql: include_str!("../migrations/0166_queues_read_scope.sql"),
    },
    Migration {
        version: 167,
        name: "calls live scope",
        // **Contracting.** The release before this reads an API token's scopes into a closed enum that refuses
        // one it does not know, so a token carrying the new scope fails its whole token list there.
        compatible_from: 167,
        sql: include_str!("../migrations/0167_calls_live_scope.sql"),
    },
    Migration {
        version: 168,
        name: "queue agents",
        // **Contracting.** The release before this reads a token's scopes into a closed enum that refuses one
        // it does not know, so a token carrying the new scope fails its whole token list there.
        compatible_from: 168,
        sql: include_str!("../migrations/0168_queue_agents.sql"),
    },
    Migration {
        version: 169,
        name: "queue agent pauses",
        // Expanding: a new table the release before never reads.
        compatible_from: 168,
        sql: include_str!("../migrations/0169_queue_agent_pauses.sql"),
    },
    Migration {
        version: 170,
        name: "call events",
        // **Contracting.** The release before this reads a token's scopes into a closed enum that refuses one
        // it does not know, so a token carrying the new scope fails its whole token list there.
        compatible_from: 170,
        sql: include_str!("../migrations/0170_call_events.sql"),
    },
    Migration {
        version: 171,
        name: "queue agent claim kind",
        // Expanding: a column with a default, which the release before never reads.
        compatible_from: 170,
        sql: include_str!("../migrations/0171_queue_agent_claim_kind.sql"),
    },
    Migration {
        version: 172,
        name: "teams line extension",
        // Expanding: a CHECK that takes everything it took before.
        compatible_from: 170,
        sql: include_str!("../migrations/0172_teams_line_extension.sql"),
    },
    Migration {
        version: 173,
        name: "calls history scope",
        // **Contracting.** The release before this reads a token's scopes into a closed enum that refuses one
        // it does not know, so a token carrying the new scope fails its whole token list there.
        compatible_from: 173,
        sql: include_str!("../migrations/0173_calls_history_scope.sql"),
    },
];

/// The Postgres schema every table, view and sequence of siphon-pbx is in. Connections have it as their
/// search path ([`crate::db`]), and the SQL elsewhere names nothing in it by schema, except where a role
/// that is not siphon-pbx reads from it (siphon-sip's credential query).
pub const SCHEMA: &str = "siphon_pbx";

/// Where a database keeps its migration bookkeeping, which is also which schema its migrations run in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Location {
    /// `siphon_pbx.schema_migrations`.
    Schema,
    /// `public.schema_migrations`, the table an earlier release made, before migration 0106 moves it.
    Legacy,
    /// Neither: a database nothing has migrated.
    Absent,
}

/// Find where `client`'s database keeps its bookkeeping. The schema's wins when both exist, which is the
/// case in an upgraded database (migration 0106 leaves a view in `public`, and that is no table).
pub async fn locate(
    client: &impl GenericClient,
) -> std::result::Result<Location, tokio_postgres::Error> {
    let moved: bool = client
        .query_one(
            "SELECT to_regclass('siphon_pbx.schema_migrations') IS NOT NULL",
            &[],
        )
        .await?
        .get(0);
    if moved {
        return Ok(Location::Schema);
    }
    // A table, with our columns, and the first migration recorded in it: a `schema_migrations` that
    // another application keeps in `public` is neither, however it is shaped.
    let shaped: bool = client
        .query_one(
            "SELECT count(*) = 3
             FROM pg_attribute
             WHERE attrelid = to_regclass('public.schema_migrations')
               AND attrelid IN (SELECT oid FROM pg_class WHERE relkind = 'r')
               AND attname IN ('version', 'name', 'compatible_from')
               AND NOT attisdropped",
            &[],
        )
        .await?
        .get(0);
    if !shaped {
        return Ok(Location::Absent);
    }
    let ours: bool = client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM public.schema_migrations WHERE version::text = '1' AND name::text = 'initial')",
            &[],
        )
        .await?
        .get(0);
    Ok(if ours {
        Location::Legacy
    } else {
        Location::Absent
    })
}

/// The schema version this release is written against.
pub fn latest_version() -> i32 {
    MIGRATIONS.last().map_or(0, |migration| migration.version)
}

/// The newest schema version applied to the database behind `client`, or 0 when no release has migrated
/// it. It only reads, for a command that has to find the schema it was written for rather than migrate.
pub async fn schema_version(client: &impl GenericClient) -> std::result::Result<i32, Error> {
    let table = match locate(client).await? {
        Location::Schema => "siphon_pbx.schema_migrations",
        Location::Legacy => "public.schema_migrations",
        Location::Absent => return Ok(0),
    };
    Ok(client
        .query_one(
            &format!("SELECT coalesce(max(version), 0) FROM {table}"),
            &[],
        )
        .await?
        .get(0))
}

/// Serialises migrations between processes. An arbitrary constant; it only has to be the same in
/// every release.
const MIGRATION_LOCK: i64 = 0x5349_5048_4f4e_5042;

/// How recently an instance must have been seen to count as running.
pub const INSTANCE_LIVENESS: Duration = Duration::from_secs(30);

/// Why migrating stopped.
#[derive(Debug, thiserror::Error)]
pub enum MigrationError {
    #[error(transparent)]
    Database(#[from] tokio_postgres::Error),
    #[error(
        "the database is at schema {applied}, migrated by a newer release that needs at least schema {needs}; this release only knows schema {known}, so it cannot run against it"
    )]
    TooNew {
        applied: i32,
        needs: i32,
        known: i32,
    },
    #[error(
        "migration {version} is recorded as {recorded:?} in the database but this release calls it {expected:?}; the database was migrated by a different build"
    )]
    Diverged {
        version: i32,
        recorded: String,
        expected: &'static str,
    },
    #[error(
        "migration {version} ({name}) would break {instances} running on schema {oldest}; it needs schema {needs} or newer. Let the older release drain and stop, then start this one again"
    )]
    OlderInstancesRunning {
        version: i32,
        name: &'static str,
        instances: String,
        oldest: i32,
        needs: i32,
    },
    #[error("the migration list is malformed: {0}")]
    Malformed(String),
}

impl From<MigrationError> for Error {
    fn from(error: MigrationError) -> Self {
        match error {
            MigrationError::Database(error) => Error::Database(error),
            other => Error::Conflict(other.to_string()),
        }
    }
}

/// What [`migrate`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    /// The versions this call applied.
    pub applied: Vec<i32>,
    /// The highest version in the database afterwards.
    pub schema_version: i32,
}

fn check_list(migrations: &[Migration]) -> std::result::Result<(), MigrationError> {
    let mut previous: Option<&Migration> = None;
    for migration in migrations {
        if migration.compatible_from > migration.version || migration.compatible_from < 1 {
            return Err(MigrationError::Malformed(format!(
                "migration {} has compatible_from {}",
                migration.version, migration.compatible_from
            )));
        }
        if let Some(previous) = previous {
            if migration.version != previous.version + 1 {
                return Err(MigrationError::Malformed(format!(
                    "migration {} follows {}; versions must count up by one",
                    migration.version, previous.version
                )));
            }
            if migration.compatible_from < previous.compatible_from {
                return Err(MigrationError::Malformed(format!(
                    "migration {} lowers compatible_from below migration {}'s",
                    migration.version, previous.version
                )));
            }
        }
        previous = Some(migration);
    }
    Ok(())
}

/// Bring the database up to `migrations`, refusing when that would break a running instance or
/// when the database is ahead of what this release can run with.
pub async fn migrate(
    client: &mut Client,
    migrations: &[Migration],
) -> std::result::Result<MigrationReport, MigrationError> {
    check_list(migrations)?;
    let known = migrations.last().map_or(0, |migration| migration.version);
    let mut applied_now = Vec::new();
    loop {
        let transaction = client.transaction().await?;
        transaction
            .execute("SELECT pg_advisory_xact_lock($1)", &[&MIGRATION_LOCK])
            .await?;
        let table = enter(&transaction).await?;
        let rows = transaction
            .query(
                &format!("SELECT version, name, compatible_from FROM {table} ORDER BY version"),
                &[],
            )
            .await?;
        let mut schema_version = 0;
        for row in &rows {
            let version: i32 = row.get(0);
            let name: String = row.get(1);
            let compatible_from: i32 = row.get(2);
            schema_version = schema_version.max(version);
            match migrations
                .iter()
                .find(|migration| migration.version == version)
            {
                Some(migration) if migration.name != name => {
                    return Err(MigrationError::Diverged {
                        version,
                        recorded: name,
                        expected: migration.name,
                    });
                }
                Some(_) => {}
                None if compatible_from > known => {
                    return Err(MigrationError::TooNew {
                        applied: version,
                        needs: compatible_from,
                        known,
                    });
                }
                None => {}
            }
        }
        let Some(next) = migrations
            .iter()
            .find(|migration| migration.version > schema_version)
        else {
            transaction.commit().await?;
            return Ok(MigrationReport {
                applied: applied_now,
                schema_version,
            });
        };
        refuse_if_older_instances_would_break(&transaction, next).await?;
        transaction.batch_execute(next.sql).await?;
        // The migration may have moved the bookkeeping (0106 does), so look again for where it is.
        let table = match locate(&transaction).await? {
            Location::Legacy => "public.schema_migrations",
            Location::Schema | Location::Absent => "siphon_pbx.schema_migrations",
        };
        transaction
            .execute(
                &format!(
                    "INSERT INTO {table} (version, name, compatible_from) VALUES ($1, $2, $3)"
                ),
                &[&next.version, &next.name, &next.compatible_from],
            )
            .await?;
        transaction.commit().await?;
        tracing::info!(
            version = next.version,
            name = next.name,
            "applied database migration"
        );
        applied_now.push(next.version);
    }
}

/// Put `transaction` where this database's migrations run, making the schema and the bookkeeping first
/// in a database nothing has migrated, and return the bookkeeping table, schema-qualified. The search
/// path is set for the transaction only, so it cannot leak into what the connection does next.
async fn enter(
    transaction: &tokio_postgres::Transaction<'_>,
) -> std::result::Result<&'static str, MigrationError> {
    match locate(transaction).await? {
        Location::Legacy => {
            transaction
                .batch_execute("SET LOCAL search_path = public")
                .await?;
            Ok("public.schema_migrations")
        }
        Location::Schema | Location::Absent => {
            transaction
                .batch_execute(
                    "CREATE SCHEMA IF NOT EXISTS siphon_pbx;
                     CREATE TABLE IF NOT EXISTS siphon_pbx.schema_migrations (
                         version integer PRIMARY KEY,
                         name text NOT NULL,
                         compatible_from integer NOT NULL,
                         applied_at timestamptz NOT NULL DEFAULT now()
                     );
                     SET LOCAL search_path = siphon_pbx",
                )
                .await?;
            Ok("siphon_pbx.schema_migrations")
        }
    }
}

async fn refuse_if_older_instances_would_break(
    transaction: &tokio_postgres::Transaction<'_>,
    migration: &Migration,
) -> std::result::Result<(), MigrationError> {
    let registry_exists: bool = transaction
        .query_one("SELECT to_regclass('instances') IS NOT NULL", &[])
        .await?
        .get(0);
    if !registry_exists {
        return Ok(());
    }
    let liveness = i64::try_from(INSTANCE_LIVENESS.as_secs()).unwrap_or(i64::MAX);
    let rows = transaction
        .query(
            "SELECT release, schema_version FROM instances
             WHERE last_seen > now() - make_interval(secs => $1::bigint::double precision)
               AND schema_version < $2
             ORDER BY schema_version",
            &[&liveness, &migration.compatible_from],
        )
        .await?;
    let Some(oldest) = rows.first().map(|row| row.get::<_, i32>(1)) else {
        return Ok(());
    };
    let instances = rows
        .iter()
        .map(|row| {
            let release: String = row.get(0);
            let schema: i32 = row.get(1);
            format!("release {release} (schema {schema})")
        })
        .collect::<Vec<_>>()
        .join(", ");
    Err(MigrationError::OlderInstancesRunning {
        version: migration.version,
        name: migration.name,
        instances,
        oldest,
        needs: migration.compatible_from,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn migration(version: i32, compatible_from: i32) -> Migration {
        Migration {
            version,
            name: "m",
            compatible_from,
            sql: "",
        }
    }

    #[test]
    fn the_shipped_list_is_well_formed() {
        check_list(MIGRATIONS).expect("well formed");
        assert_eq!(
            latest_version(),
            i32::try_from(MIGRATIONS.len()).expect("fits")
        );
    }

    #[test]
    fn versions_count_up_by_one_and_compatibility_never_goes_back() {
        assert!(check_list(&[migration(1, 1), migration(3, 1)]).is_err());
        assert!(check_list(&[migration(1, 1), migration(2, 3)]).is_err());
        assert!(check_list(&[migration(1, 1), migration(2, 2), migration(3, 1)]).is_err());
        check_list(&[migration(1, 1), migration(2, 1), migration(3, 2)]).expect("valid");
    }
}
