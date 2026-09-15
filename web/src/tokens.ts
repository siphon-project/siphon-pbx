// API tokens on their page: whether one still works, and where a program points its MCP client.

import type { ApiToken } from "./api/types";

/** The lifetimes a token can be given, in days. The server takes 1 to 365. */
export const LIFETIMES = [30, 90, 365] as const;

/** The lifetime a new token gets unless another is chosen, the same as the server's default. */
export const DEFAULT_LIFETIME = 90;

/** Whether a token has expired at `now`, in milliseconds. An expired token stays listed until it is revoked. */
export function expired(token: Pick<ApiToken, "expires_at">, now: number = Date.now()): boolean {
  return Date.parse(token.expires_at) <= now;
}

/** The MCP endpoint of the organisation whose hostname the page was served from. */
export function mcpEndpoint(origin: string): string {
  return `${origin.replace(/\/+$/, "")}/mcp`;
}
