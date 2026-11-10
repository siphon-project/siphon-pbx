// What the recording delivery pages decide without asking the server: whether a form can be saved, and how an
// upload's state reads. The server checks everything again (the address against the private networks the
// operator named, for one); this only keeps a form from being submitted that is plainly not one.

import type { RecordingUpload, RecordingUploadState } from "./api/types";

/** The longest address the server accepts. */
export const MAX_URL = 2048;

/** Why a receiver form cannot be saved, or null. `hasToken` is whether one is stored, which makes the field
 *  optional. */
export function receiverProblem(url: string, token: string, hasToken: boolean): string | null {
  const address = url.trim();
  if (address === "") return "Enter the address uploads are sent to.";
  if (address.length > MAX_URL) return `The address may have at most ${MAX_URL} characters.`;
  if (!/^https?:\/\/[^\s/?#@]+/.test(address)) return "The address must begin https:// (or http:// on a private network).";
  if (token.trim() === "" && !hasToken) return "Enter the token the receiver expects as its Bearer credential.";
  if (/\s/.test(token.trim())) return "The token has no spaces in it: it is sent in an Authorization header.";
  return null;
}

/** An upload's state in words. */
export function stateLabel(state: RecordingUploadState): string {
  switch (state) {
    case "awaiting_recordings":
      return "Waiting for the audio";
    case "due":
      return "Queued";
    case "delivered":
      return "Delivered";
    case "dead":
      return "Given up";
  }
}

/** Whether a Resend is offered: for one given up or already delivered, and only while the audio is kept. */
export function canResend(upload: RecordingUpload): boolean {
  return (upload.state === "dead" || upload.state === "delivered") && upload.audio_kept;
}

/** Why a Resend is not offered, for the tooltip, or null when it is. */
export function whyNotResent(upload: RecordingUpload): string | null {
  if (canResend(upload)) return null;
  if (upload.state === "awaiting_recordings" || upload.state === "due") return "It is still queued and will be sent.";
  return "The recording retention has removed this call's audio, so there is nothing left to send.";
}

export const UPLOAD_FILTERS: { value: RecordingUploadState | ""; label: string }[] = [
  { value: "", label: "All" },
  { value: "dead", label: "Given up" },
  { value: "due", label: "Queued" },
  { value: "awaiting_recordings", label: "Waiting for the audio" },
  { value: "delivered", label: "Delivered" },
];
