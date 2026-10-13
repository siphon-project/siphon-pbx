// Choosing the language the app speaks to the person signed in, from the account menu. The choice applies
// as soon as it is saved: everything on the page answers in it without a reload.

import { useState } from "react";
import { type Locale, LOCALES, t } from "../i18n";
import { Modal } from "./Modal";
import { toastError } from "./Toasts";

/** A person's own language: what they chose, what "automatic" falls back to for them, and the call that
 *  saves a new choice (null for automatic) and applies it. */
export interface LanguageChoice {
  chosen: Locale | null;
  /** Who falls back where: a user to their organisation's language and then the browser's, an operator
   *  to the browser's alone. */
  automatic: "user" | "operator";
  choose: (locale: Locale | null) => Promise<void>;
}

/** The options a picker lists, in order: automatic first, then every language by its own name. */
export function languageOptions(): { value: Locale | null; label: string }[] {
  return [
    { value: null, label: t("account.language.automatic") },
    ...LOCALES.map((locale) => ({ value: locale, label: t(`locale.name.${locale}`) })),
  ];
}

export function LanguageDialog({ language, onClose }: { language: LanguageChoice; onClose: () => void }) {
  const [busy, setBusy] = useState(false);

  const choose = async (value: Locale | null) => {
    if (value === language.chosen || busy) return;
    setBusy(true);
    try {
      await language.choose(value);
    } catch (error) {
      toastError(error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      title={t("account.language")}
      onClose={onClose}
      width={380}
      footer={
        <button className="btn" type="button" onClick={onClose}>
          {t("account.language.close")}
        </button>
      }
    >
      <div className="stack-tight" role="radiogroup" aria-label={t("account.language")}>
        {languageOptions().map((option) => {
          const selected = option.value === language.chosen;
          return (
            <button
              key={option.value ?? "automatic"}
              className={selected ? "card card-choice selected" : "card card-choice"}
              type="button"
              role="radio"
              aria-checked={selected}
              disabled={busy}
              onClick={() => void choose(option.value)}
            >
              <span style={{ fontWeight: 500, display: "block" }}>{option.label}</span>
              {option.value === null ? (
                <span className="faint" style={{ fontSize: 12.5 }}>
                  {t(language.automatic === "user" ? "account.language.automatic.user" : "account.language.automatic.operator")}
                </span>
              ) : null}
            </button>
          );
        })}
      </div>
    </Modal>
  );
}
