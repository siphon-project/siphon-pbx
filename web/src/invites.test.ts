import { describe, expect, it } from "vitest";
import { inviteNotice } from "./invites";

const UNTIL = "6 Oct 2026";

describe("inviteNotice", () => {
  it("says the link was emailed, and that it is still shown in case the mail does not arrive", () => {
    const notice = inviteNotice({ email: "kim@example.com", emailed: "sent" }, UNTIL);
    expect(notice.tone).toBe("ok");
    expect(notice.icon).toBe("check");
    expect(notice.text).toBe(
      "Emailed to kim@example.com. The link is here too, in case the mail does not arrive. It works once, until 6 Oct 2026, and is not shown again.",
    );
  });

  it("says no mail server is set up, and to copy the link", () => {
    const notice = inviteNotice({ email: "kim@example.com", emailed: "not_configured" }, UNTIL);
    expect(notice.tone).toBe("info");
    expect(notice.icon).toBe("mail");
    expect(notice.text).toBe(
      "No mail server is set up, so copy the link and send it to kim@example.com yourself. It works once, until 6 Oct 2026, and is not shown again.",
    );
    // Nothing went wrong, so nothing reads as though it did.
    expect(notice.text).not.toMatch(/could not|refused|failed/i);
  });

  it("says what the mail server said when it did not take the invite, and to copy the link", () => {
    const notice = inviteNotice(
      {
        email: "kim@example.com",
        emailed: "failed",
        email_error: "the mail server at 127.0.0.1:587 did not take the message: transient error (451): 4.3.0 Try again later.",
      },
      UNTIL,
    );
    expect(notice.tone).toBe("warn");
    expect(notice.icon).toBe("warning");
    expect(notice.text).toBe(
      "It could not be emailed: the mail server at 127.0.0.1:587 did not take the message: transient error (451): 4.3.0 Try again later. Copy the link and send it to kim@example.com yourself. It works once, until 6 Oct 2026, and is not shown again.",
    );
  });

  it("still says to copy the link when a failure carries no reason", () => {
    for (const email_error of [undefined, "", "  "]) {
      const notice = inviteNotice({ email: "kim@example.com", emailed: "failed", email_error }, UNTIL);
      expect(notice.tone).toBe("warn");
      expect(notice.text).toBe(
        "It could not be emailed. Copy the link and send it to kim@example.com yourself. It works once, until 6 Oct 2026, and is not shown again.",
      );
    }
  });

  it("never claims an invite was emailed unless the server took it", () => {
    for (const emailed of ["not_configured", "failed"] as const) {
      expect(inviteNotice({ email: "kim@example.com", emailed }, UNTIL).text).not.toMatch(/^Emailed to/);
    }
  });
});
