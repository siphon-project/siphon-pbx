import type { Extension } from "./api/types";

/** What the Extensions page says about an extension whose registration is switched off, or null while it is on. */
export function registrationOff(extension: Pick<Extension, "registration_allowed">): { text: string; title: string } | null {
  if (extension.registration_allowed) return null;
  return {
    text: "registration off",
    title: "Its phone cannot register and is not rung. Flows can still send calls to it, and it reads as unavailable.",
  };
}
