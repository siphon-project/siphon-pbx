// API tokens on their page: whether one still works, and where a program points its MCP client.

import type { ApiToken, ApiTokenScope } from "./api/types";

/** What a token may be given, as the issue form offers it. */
export const TOKEN_SCOPES: { scope: ApiTokenScope; label: string }[] = [
  { scope: "flows:read", label: "Read call flows through MCP" },
  { scope: "calls:originate", label: "Place calls to a voice bot or an extension (POST /api/v1/calls)" },
  { scope: "recordings:read", label: "List recordings and download their audio (GET /api/v1/recordings)" },
  { scope: "calls:web", label: "Ask for web-call tokens that let a browser call into a flow (POST /api/v1/web-calls)" },
  { scope: "calls:translate", label: "Switch a live call's translation on and off (POST and DELETE /api/v1/calls/live/{id}/translation)" },
  { scope: "cdrs:read", label: "Pull call detail records by cursor (GET /api/v1/cdrs)" },
  { scope: "prompts:read", label: "List prompts and download their audio (GET /api/v1/prompts)" },
  { scope: "prompts:write", label: "Upload, replace and delete prompts (POST /api/v1/prompts)" },
  { scope: "transfers:read", label: "Read the voice bot's transfer destinations (GET /api/v1/settings/transfer-destinations)" },
  { scope: "transfers:write", label: "Replace the voice bot's transfer destinations (PUT /api/v1/settings/transfer-destinations)" },
  { scope: "queues:read", label: "Read how the queues are doing right now (GET /api/v1/queues/status)" },
  { scope: "calls:live", label: "Read the calls that are up right now, callers included (GET /api/v1/calls/live)" },
  { scope: "queues:agents", label: "Log agents in and out of queues (PUT /api/v1/queues/{id}/agents/{number})" },
  { scope: "calls:events", label: "Follow calls and queues as they happen, as a stream of events (GET /api/v1/calls/events)" },
  { scope: "calls:history", label: "Read what happened to one call, while it is up and after it (GET /api/v1/calls/history)" },
];

/** What one of a token's scopes lets it do, in a few words for its row in the list. */
export function scopeSummary(scope: ApiTokenScope): string {
  switch (scope) {
    case "flows:read":
      return "reads flows";
    case "calls:originate":
      return "places calls";
    case "recordings:read":
      return "reads recordings";
    case "calls:web":
      return "asks for web-call tokens";
    case "calls:translate":
      return "switches call translation";
    case "cdrs:read":
      return "pulls call detail records";
    case "prompts:read":
      return "reads prompts";
    case "prompts:write":
      return "uploads and deletes prompts";
    case "transfers:read":
      return "reads transfer destinations";
    case "transfers:write":
      return "sets transfer destinations";
    case "queues:read":
      return "reads queue status";
    case "calls:live":
      return "reads live calls";
    case "queues:agents":
      return "logs queue agents in and out";
    case "calls:events":
      return "follows call events";
    case "calls:history":
      return "reads a call's history";
  }
}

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
