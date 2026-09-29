import { describe, expect, it } from "vitest";
import type { MailTransport, OrganisationMail } from "./api/types";
import { blankMailForm, describeInstanceDefault, mailForm, mailProblems, mailSettings, serverAddress } from "./mail";

// What the server answers for an organisation with its own server and the instance default beside it: the
// shape `GET /api/v1/mail` emits, with the password never among it.
const stored: MailTransport = {
  host: "mail.office.example.com",
  port: 587,
  security: "starttls",
  username: "office-user",
  has_password: true,
  from_address: "office@office.example.com",
  from_name: "Example Office",
  updated_at: "2026-09-29T09:00:00Z",
};
const settings: OrganisationMail = {
  own: stored,
  instance_default: {
    host: "smtp.example.com",
    port: 465,
    security: "tls",
    from_address: "pbx@example.com",
    from_name: null,
  },
  leaves_through: "organisation",
};

describe("a mail server form", () => {
  it("starts from a stored server with the password blank, and sends a blank password as keep", () => {
    const form = mailForm(stored);
    expect(form.password).toBe("");
    expect(form.port).toBe("587");
    expect(mailProblems(form, true)).toEqual([]);
    expect(mailSettings(form)).toEqual({
      host: "mail.office.example.com",
      port: 587,
      security: "starttls",
      username: "office-user",
      password: null,
      from_address: "office@office.example.com",
      from_name: "Example Office",
    });
  });

  it("refuses a connection without protection to anything but a loopback address", () => {
    const form = { ...blankMailForm(), security: "plain" as const, port: "25", fromAddress: "pbx@example.com" };
    // The same form to loopback is accepted, so the refusal below is the rule and not a form that
    // cannot be saved at all.
    expect(mailProblems({ ...form, host: "127.0.0.1" }, false)).toEqual([]);
    expect(mailProblems({ ...form, host: "[::1]" }, false)).toEqual([]);
    for (const host of ["smtp.example.com", "192.0.2.10", "localhost"]) {
      expect(mailProblems({ ...form, host }, false)[0]).toContain("clear text");
      expect(mailProblems({ ...form, host, security: "starttls" }, false)).toEqual([]);
    }
  });

  it("asks for a password with a new user name, and for a user name with a password", () => {
    const form = { ...blankMailForm(), host: "smtp.example.com", fromAddress: "pbx@example.com" };
    expect(mailProblems(form, false)).toEqual([]);
    expect(mailProblems({ ...form, username: "pbx" }, false)[0]).toContain("password");
    expect(mailProblems({ ...form, username: "pbx" }, true)).toEqual([]);
    expect(mailProblems({ ...form, password: "secret" }, false)[0]).toContain("user name");
    expect(mailProblems({ ...form, username: "pbx", password: "pasted\n" }, false)[0]).toContain("line break");
    // A password without a user name is never sent.
    expect(mailSettings({ ...form, password: "secret" }).password).toBeNull();
  });

  it("wants the port apart from the host, and a sender address", () => {
    const form = { ...blankMailForm(), host: "smtp.example.com", fromAddress: "pbx@example.com" };
    expect(mailProblems({ ...form, host: "smtp.example.com:587" }, false)[0]).toContain("port");
    expect(mailProblems({ ...form, host: "2001:db8::25" }, false)).toEqual([]);
    expect(mailProblems({ ...form, port: "0" }, false)[0]).toContain("port");
    expect(mailProblems({ ...form, port: "70000" }, false)[0]).toContain("port");
    expect(mailProblems({ ...form, fromAddress: "pbx" }, false)[0]).toContain("sent from");
  });

  it("names where mail goes the way an administrator reads it", () => {
    expect(serverAddress(stored)).toBe("mail.office.example.com:587");
    expect(serverAddress({ host: "2001:db8::25", port: 25 })).toBe("[2001:db8::25]:25");
    expect(settings.instance_default && describeInstanceDefault(settings.instance_default)).toBe(
      "smtp.example.com:465, from pbx@example.com",
    );
  });
});
