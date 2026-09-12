# Changelog

All notable changes to siphon-pbx are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/), and the project follows
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- Call-flow model, validator, sans-IO executor, queue engine and deterministic simulator
  (`siphon-pbx-flow`).
- The server: Postgres storage with embedded migrations, first-run setup behind a one-time code,
  sessions, and a JSON API for extensions, prompts, mailboxes, schedules, overrides, queues and flows
  (`siphon-pbx-core`, `siphon-pbx-api`, `siphon-pbx`).
- Flows are edited as drafts with a revision (so two tabs cannot overwrite each other), published as
  immutable versions, and rolled back by making an earlier version live again. A published version's
  inbound numbers claim those numbers system-wide.
- The web UI: setup wizard, flow editor on a canvas with validation and the simulator, and pages for
  extensions, schedules, overrides, queues, voicemail boxes and prompts.
- Rolling upgrades: migrations declare the oldest release that can still run against them, a release
  refuses to start against a schema it cannot serve, and a migration that would break a running older
  release waits for it to stop. Running instances are listed in the UI.
- A compose stack that generates its own secrets on first start.
