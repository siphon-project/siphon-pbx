// A voice block's pool of bots, as a form: the pure half, so it can be tested without rendering anything.
//
// The distribution rule itself runs on the server (and in the simulator); what is here is only what the
// editor shows and the limits it keeps the author inside, the same ones the validator refuses at publish.

import type { BotPool, PoolMember } from "./model";

export const MIN_POOL_MEMBERS = 2;
export const MAX_POOL_MEMBERS = 10;
export const MAX_POOL_WEIGHT = 1000;
export const MAX_POOL_CONCURRENT = 10000;

/**
 * What each weight comes to as a share of the total, in whole percent, the last member taking the rounding
 * so the shares add up to 100. The same arithmetic as the server's `share_percent`, so what the editor
 * shows is what the rule means.
 */
export function sharePercent(weights: number[]): number[] {
  const total = weights.reduce((sum, weight) => sum + weight, 0);
  if (total <= 0) return weights.map(() => 0);
  const shares = weights.map((weight) => Math.floor((weight * 100) / total));
  const given = shares.reduce((sum, share) => sum + share, 0);
  const last = shares.length - 1;
  shares[last] = (shares[last] ?? 0) + Math.max(0, 100 - given);
  return shares;
}

/** A pool of two, the shape a block takes the moment its author asks for several bots: the bot it named
 *  (when it named one) first, and a second left empty for the author to choose. Never filled in with a
 *  bot nobody read. */
export function startPool(first: string | null): BotPool {
  return {
    rule: "percentage",
    members: [
      { bot: first ?? "", weight: 1 },
      { bot: "", weight: 1 },
    ],
  };
}

/** The pool with one member replaced. */
export function withMember(pool: BotPool, index: number, member: PoolMember): BotPool {
  return { ...pool, members: pool.members.map((candidate, other) => (other === index ? member : candidate)) };
}

/** The pool with a member added, unless it is already at the limit. */
export function withAddedMember(pool: BotPool): BotPool {
  if (pool.members.length >= MAX_POOL_MEMBERS) return pool;
  return { ...pool, members: [...pool.members, { bot: "", weight: 1 }] };
}

/** The pool with a member taken out, unless that would leave fewer than the minimum. */
export function withoutMember(pool: BotPool, index: number): BotPool {
  if (pool.members.length <= MIN_POOL_MEMBERS) return pool;
  return { ...pool, members: pool.members.filter((_, other) => other !== index) };
}

/** What is wrong with a pool, as the author should hear it, or an empty list. Mirrors the validator's
 *  `InvalidBotPool` checks that an editor can see without the directory. */
export function poolProblems(pool: BotPool): string[] {
  const problems: string[] = [];
  if (pool.members.length < MIN_POOL_MEMBERS) problems.push(`a pool needs at least ${MIN_POOL_MEMBERS} bots`);
  if (pool.members.some((member) => member.bot === "")) problems.push("choose a bot for every row");
  const chosen = pool.members.map((member) => member.bot).filter((bot) => bot !== "");
  if (new Set(chosen).size !== chosen.length) problems.push("a bot can be in the pool only once");
  if (pool.members.some((member) => !Number.isInteger(member.weight) || member.weight < 1 || member.weight > MAX_POOL_WEIGHT)) {
    problems.push(`a weight is a whole number from 1 to ${MAX_POOL_WEIGHT}`);
  }
  if (
    pool.members.some(
      (member) =>
        member.max_concurrent !== undefined &&
        (!Number.isInteger(member.max_concurrent) || member.max_concurrent < 1 || member.max_concurrent > MAX_POOL_CONCURRENT),
    )
  ) {
    problems.push(`a maximum is a whole number from 1 to ${MAX_POOL_CONCURRENT}`);
  }
  return problems;
}

/** A line for a canvas card: the rule and how many bots. */
export function poolSummary(pool: BotPool): string {
  return `${pool.members.length} bots · ${pool.rule === "load" ? "least busy" : "by percentage"}`;
}
