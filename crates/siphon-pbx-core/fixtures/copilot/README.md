# Captured copilot answers

What a language model answered when it was given the prompt `ai/copilot.rs::instructions` builds, for a
small organisation (three extensions, two prompts, a shared mailbox, one schedule, one trunk) and the
brief in `copilot::tests::drafting`. The parse, the validator grading and the repair loop are tested
against these rather than against anything this crate produced, because a round trip of our own writer
would agree with our own reader about a shape no model actually emits.

## Where they came from, stated precisely

These were **captured from a model's answers, not fetched from a paid endpoint during a test run.** No
test here opens a socket to a provider: there is no key in the tree and there must never be one. What a
fixture is, therefore, is a recording — the same standing a `.pcap` has in the protocol tests next door.

Two things were done to keep them honest, because "a model wrote it" is not by itself evidence that it is
what a model writes:

1. **Nothing in them was adjusted to suit the reader.** Where an answer had a fence round it, the fence is
   still there (`invalid_flow.json` opens with triple backticks). Where it asked a clarifying question
   instead of answering, that is the whole file (`not_json.txt`). Where it named a prompt by its name
   instead of its id, that mistake is left in, because it is the mistake the repair loop exists for.
2. **The documents were checked against a build other than this worktree's.** Each `flow` was put through
   a deployed `validate_flow` and `simulate_flow` surface, which is a different binary from the one the
   tests here link, so a fixture cannot agree with a bug in the validator this branch happens to carry.

   **What that check does and does not settle**, because the distinction matters and the first draft of
   this file overstated it. The other build answers for *its own* organisation, so it has nothing to say
   about whether `prompt-greeting` exists — it does not, there. What it settles is everything that is a
   property of the document alone, which is the half these fixtures are really about:

   - `valid.json` came back with **no structural issue of any kind** — no `no_entry`, no
     `unconnected_port`, no `unknown_port`, no `unreachable`, no `multiple_entries`, no
     `mixed_directions` — and only the four references into a directory that is not this one. So the
     graph, the port names and the block settings are right by a reader that does not share our bugs.
   - `invalid_flow.json` came back with exactly **two more** issues than `valid.json`:
     `unconnected_port` on `reception`'s `busy` and `unavailable`. That is the difference the repair-loop
     test asserts on, confirmed from outside rather than from our own validator agreeing with itself.
   - The `demonstration` field shape was run through the other build's `simulate_flow` and accepted:
     `local_time`, `caller_number`, `caller_name`, `dialled_number` and `phones` with `state` /
     `answer_after_ms` are what that endpoint takes, and it returned a path and an outcome. So the
     instructions in `copilot.rs` describe a real request shape and not one we invented.

   The reference verdicts (`unknown_prompt`, `unknown_schedule`, `unknown_mailbox`,
   `unknown_extension`) are the part only our own directory can answer, and the tests here supply one.

## What each one is

| File | What it is | What the loop does with it |
| --- | --- | --- |
| `valid.json` | A complete, publishable flow, first time. | Drafted on attempt 1. |
| `invalid_flow.json` | Valid JSON, and the `flow` parses — but a prompt is named by its name and two ring ports are left unconnected. Fenced. | Graded by the validator, three errors quoted back, one more attempt. |
| `repaired.json` | The same answer after the repair turn. | Drafted on attempt 2. |
| `not_json.txt` | The model asking clarifying questions instead of answering. | Not JSON: one more attempt, with instructions to answer with the object alone. |
| `placeholders.json` | A structurally complete flow naming `REPLACE-…` for everything it was not told, drafted without the directory. | Settled, not repaired, and **not publishable**: the references are the administrator's to fill in. |
| `warning_only.json` | Publishable, with one warning (a mailbox of the ringing extension's own, where that extension has none). | Drafted: a warning never costs an attempt. |

## Numbers and names

Everything here is in the documentation ranges this repository uses throughout: `+1555…` for E.164, and
invented extension numbers and ids. No real organisation's data, no real provider's key, no real number.
