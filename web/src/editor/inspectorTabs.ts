// The tabs of the flow editor's inspector. The copilot's is offered only where it can answer: the server says
// whether a model is set up (`/flows/copilot`, open to anybody who may edit flows), and until it has said, or
// when it cannot be asked, the tab is absent rather than broken.

export type InspectorTab = "block" | "flow" | "copilot" | "history";

/** The tabs to show, in order. `copilotAvailable` is null until the server has answered. */
export function inspectorTabs(copilotAvailable: boolean | null): InspectorTab[] {
  return copilotAvailable === true ? ["block", "flow", "copilot", "history"] : ["block", "flow", "history"];
}
