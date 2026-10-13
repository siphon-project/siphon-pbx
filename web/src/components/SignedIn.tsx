// Who is signed in, and the ways to change the password, set up two-step sign-in, manage passkeys, choose
// the theme or leave.
// An organisation's app and the operator console show it at the foot of the sidebar. The flow editor has
// no sidebar, so it opens the same actions from a button in its top bar.

import { type ReactNode, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { PasskeysApi, SecondFactorApi } from "../api/client";
import { avatarTint, initials } from "../format";
import { t } from "../i18n";
import { THEMES, setTheme, useTheme } from "../theme";
import { ChangePassword } from "./ChangePassword";
import { HelpLinks } from "./HelpLinks";
import { Icon, type IconName } from "./Icon";
import { LanguageDialog, type LanguageChoice } from "./Language";
import { Passkeys } from "./Passkeys";
import { toastError } from "./Toasts";
import { TwoStepSignIn } from "./TwoStepSignIn";

/** Ends the session on the server, then signs the browser out whatever it answered: a session the
 *  server could not end is reported, never a reason to stay signed in here. */
export async function endSession(end: () => Promise<unknown>, onSignedOut: () => void): Promise<void> {
  try {
    await end();
  } catch (error) {
    toastError(error);
  }
  onSignedOut();
}

/** Who is signed in, and the calls that change how they sign in or end their session. */
export interface Account {
  name: string;
  email: string;
  signOut: () => Promise<unknown>;
  changePassword: (currentPassword: string, newPassword: string) => Promise<unknown>;
  secondFactor: SecondFactorApi;
  passkeys: PasskeysApi;
  /** The language they see, and the way to choose another. */
  language: LanguageChoice;
  onSignedOut: () => void;
}

interface AccountAction {
  label: string;
  icon: IconName;
  run: () => void;
}

type AccountDialog = "change-password" | "two-step" | "passkeys" | "language";

/** The account's actions and the dialogs they open. The sidebar and the top bar lay them out each their
 *  own way, and this keeps what they offer the same. */
function useAccountActions(account: Account): {
  leaving: boolean;
  settings: AccountAction[];
  signOut: AccountAction;
  dialog: ReactNode;
} {
  const [leaving, setLeaving] = useState(false);
  const [opened, setOpened] = useState<AccountDialog | null>(null);
  const close = () => setOpened(null);

  let dialog: ReactNode = null;
  if (opened === "change-password") dialog = <ChangePassword change={account.changePassword} onClose={close} />;
  else if (opened === "two-step") dialog = <TwoStepSignIn secondFactor={account.secondFactor} onClose={close} />;
  else if (opened === "passkeys") dialog = <Passkeys passkeys={account.passkeys} onClose={close} />;
  else if (opened === "language") dialog = <LanguageDialog language={account.language} onClose={close} />;

  return {
    leaving,
    settings: [
      { label: "Change password", icon: "key", run: () => setOpened("change-password") },
      { label: "Two-step sign-in", icon: "shield", run: () => setOpened("two-step") },
      { label: "Passkeys", icon: "passkey", run: () => setOpened("passkeys") },
      { label: t("account.language"), icon: "language", run: () => setOpened("language") },
    ],
    signOut: {
      label: "Sign out",
      icon: "signout",
      run: () => {
        setLeaving(true);
        void endSession(account.signOut, account.onSignedOut);
      },
    },
    // On the page itself, not in the sidebar's small monospaced type or inside a top bar.
    dialog: dialog ? createPortal(dialog, document.body) : null,
  };
}

/** The theme as three choices side by side, the one in use marked. Compact, the sidebar's: icons only, each
 *  named for a screen reader and on hover. */
export function ThemePicker({ compact = false }: { compact?: boolean }) {
  const theme = useTheme();
  return (
    <div className={compact ? "seg theme-picker compact" : "seg theme-picker"} role="radiogroup" aria-label="Theme">
      {THEMES.map((option) => (
        <button
          key={option.value}
          type="button"
          role="radio"
          aria-checked={theme === option.value}
          aria-label={compact ? `${option.label} theme` : undefined}
          title={compact ? `${option.label} theme` : undefined}
          className={theme === option.value ? "on" : undefined}
          onClick={() => setTheme(option.value)}
        >
          <Icon name={option.icon} size={14} />
          {compact ? null : option.label}
        </button>
      ))}
    </div>
  );
}

export function SignedIn(account: Account) {
  const { leaving, settings, signOut, dialog } = useAccountActions(account);

  return (
    <>
      <div className="signed-in">
        <span className="avatar" style={avatarTint(account.email)}>
          {initials(account.name)}
        </span>
        <span className="who">
          <span className="name" title={account.name}>
            {account.name}
          </span>
          <span className="email" title={account.email}>
            {account.email}
          </span>
        </span>
        <span className="actions">
          {[...settings, signOut].map((action) => (
            <button
              key={action.label}
              className="ghost"
              type="button"
              title={action.label}
              aria-label={action.label}
              disabled={leaving}
              onClick={action.run}
            >
              <Icon name={action.icon} />
            </button>
          ))}
        </span>
        {dialog}
      </div>
      <ThemePicker compact />
    </>
  );
}

/** The same in a top bar with no sidebar beside it: a button with the name opens a menu with the address
 *  and the actions. Escape or a press outside closes the menu. */
export function AccountMenu(account: Account) {
  const { leaving, settings, signOut, dialog } = useAccountActions(account);
  const [open, setOpen] = useState(false);
  const container = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      setOpen(false);
      button.current?.focus();
    };
    // The button counts as inside, so pressing it again closes the menu instead of closing and reopening it.
    const onPointer = (event: PointerEvent) => {
      if (!(event.target instanceof Node && container.current?.contains(event.target))) setOpen(false);
    };
    window.addEventListener("keydown", onKey);
    // Capturing, so a press the canvas stops on its way still closes the menu.
    window.addEventListener("pointerdown", onPointer, true);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("pointerdown", onPointer, true);
    };
  }, [open]);

  const pick = (action: AccountAction) => {
    setOpen(false);
    action.run();
  };

  return (
    <div className="account-menu" ref={container}>
      <button
        ref={button}
        className={open ? "account-button open" : "account-button"}
        type="button"
        aria-expanded={open}
        disabled={leaving}
        onClick={() => setOpen(!open)}
      >
        <span className="avatar" style={avatarTint(account.email)}>
          {initials(account.name)}
        </span>
        <span className="name">{account.name}</span>
        <Icon name="chevron" size={12} className="chevron" />
      </button>
      {open ? (
        <div className="float account-menu-list">
          <div className="account-who">
            <span className="name" title={account.name}>
              {account.name}
            </span>
            <span className="email" title={account.email}>
              {account.email}
            </span>
          </div>
          {settings.map((action) => (
            <button key={action.label} className="account-action" type="button" onClick={() => pick(action)}>
              <Icon name={action.icon} />
              {action.label}
            </button>
          ))}
          <span className="account-divider" />
          <ThemePicker />
          <span className="account-divider" />
          <HelpLinks variant="menu" />
          <button className="account-action" type="button" onClick={() => pick(signOut)}>
            <Icon name={signOut.icon} />
            {signOut.label}
          </button>
        </div>
      ) : null}
      {dialog}
    </div>
  );
}

/** The same actions on a page of their own, as buttons, for the account page. */
export function AccountActions(account: Account) {
  const { leaving, settings, signOut, dialog } = useAccountActions(account);
  return (
    <div className="row" style={{ flexWrap: "wrap", gap: 8 }}>
      {[...settings, signOut].map((action) => (
        <button key={action.label} className="btn" type="button" disabled={leaving} onClick={action.run}>
          <Icon name={action.icon} />
          {action.label}
        </button>
      ))}
      {dialog}
    </div>
  );
}
