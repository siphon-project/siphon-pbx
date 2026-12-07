// The operator console, at the operator address: the organisations on this siphon-pbx, every call
// captured, the operators who run it and the tokens programs act as them with, the mail server it sends through, the voice bot it provides every
// organisation, its brand, its security settings, and the system itself.

import { type ReactNode, useEffect, useState } from "react";
import { api } from "../api/client";
import type { Operator, SecondFactorRequirement } from "../api/types";
import { Brand } from "../components/Brand";
import { GraceBanner } from "../components/GraceBanner";
import type { Locale } from "../i18n";
import { Icon, type IconName } from "../components/Icon";
import { AccountContext } from "../components/Page";
import type { Account } from "../components/SignedIn";
import { Link, match, navigate, useLocation } from "../router";
import { BrandingPage } from "./Branding";
import { Captures } from "./Captures";
import { MailPage } from "./Mail";
import { Operators } from "./Operators";
import { OrganisationPage } from "./Organisation";
import { SecurityPage } from "./Security";
import { Organisations } from "./Organisations";
import { SystemPage } from "./System";
import { OperatorTokens } from "./Tokens";
import { RecordingDeliveryPage } from "./RecordingDelivery";
import { OperatorCallRecords } from "./CallRecords";
import { CdrDeliveryPage } from "./CdrDelivery";
import { RetentionPage } from "./Retention";
import { StoragePage } from "./Storage";
import { AnnouncementEndpointPage } from "./AnnouncementEndpoint";
import { VoiceBotPage } from "./VoiceBot";
import { TranslatorPage } from "./Translator";

const SECTIONS: { to: string; label: string; icon: IconName }[] = [
  { to: "/organisations", label: "Organisations", icon: "people" },
  { to: "/sip", label: "SIP", icon: "pulse" },
  { to: "/operators", label: "Operators", icon: "shield" },
  { to: "/tokens", label: "API tokens", icon: "key" },
  { to: "/mail", label: "Mail", icon: "mail" },
  { to: "/voice-bot", label: "Voice bot", icon: "bot" },
  { to: "/translator", label: "Translator", icon: "speech" },
  { to: "/announcement-endpoint", label: "Announcement endpoint", icon: "speaker" },
  { to: "/recording-delivery", label: "Recording delivery", icon: "record" },
  { to: "/call-records", label: "Call records", icon: "transcript" },
  { to: "/cdr-delivery", label: "CDR delivery", icon: "transcript" },
  { to: "/retention", label: "Retention", icon: "clock" },
  { to: "/storage", label: "Storage", icon: "queue" },
  { to: "/branding", label: "Branding", icon: "palette" },
  { to: "/security", label: "Security", icon: "lock" },
  { to: "/system", label: "System", icon: "server" },
];

export function Console({
  operator,
  locale,
  requirement,
  onLocale,
  onSessionChanged,
  release,
  onSignedOut,
}: {
  operator: Operator;
  /** The language the operator chose, or null for their browser's. */
  locale: Locale | null;
  onLocale: (locale: Locale | null) => void;
  /** Whether a second factor is owed, and until when. */
  requirement: SecondFactorRequirement;
  /** The session's standing may have changed (a second factor was set up): read it again. */
  onSessionChanged: () => void;
  release: string;
  onSignedOut: () => void;
}) {
  const { path } = useLocation();
  const [graceDismissed, setGraceDismissed] = useState(false);

  useEffect(() => {
    if (!SECTIONS.some((section) => path.startsWith(section.to))) navigate("/organisations", { replace: true });
  }, [path]);

  const opened = match("/organisations/:id", path);
  let page: ReactNode;
  if (opened?.id) page = <OrganisationPage id={opened.id} key={opened.id} />;
  else if (path.startsWith("/sip")) page = <Captures />;
  else if (path.startsWith("/operators")) page = <Operators me={operator} />;
  else if (path.startsWith("/tokens")) page = <OperatorTokens />;
  else if (path.startsWith("/mail")) page = <MailPage />;
  else if (path.startsWith("/voice-bot")) page = <VoiceBotPage />;
  else if (path.startsWith("/translator")) page = <TranslatorPage />;
  else if (path.startsWith("/announcement-endpoint")) page = <AnnouncementEndpointPage />;
  else if (path.startsWith("/recording-delivery")) page = <RecordingDeliveryPage />;
  else if (path.startsWith("/call-records")) page = <OperatorCallRecords />;
  else if (path.startsWith("/cdr-delivery")) page = <CdrDeliveryPage />;
  else if (path.startsWith("/retention")) page = <RetentionPage />;
  else if (path.startsWith("/storage")) page = <StoragePage />;
  else if (path.startsWith("/branding")) page = <BrandingPage release={release} />;
  else if (path.startsWith("/security")) page = <SecurityPage />;
  else if (path.startsWith("/system")) page = <SystemPage />;
  else page = <Organisations />;

  const account: Account = {
    name: operator.name,
    email: operator.email,
    signOut: api.operator.signOut,
    changePassword: api.operator.changePassword,
    secondFactor: api.operator.secondFactor,
    passkeys: api.operator.passkeys,
    language: {
      chosen: locale,
      automatic: "operator",
      choose: async (chosen) => onLocale((await api.operator.setLocale(chosen)).locale),
    },
    onSignedOut,
  };

  return (
    <div className="shell">
      <aside className="sidebar">
        <Brand layout="sidebar" tag="operator" />
        <nav className="nav" aria-label="Main">
          <div className="nav-label">System</div>
          {SECTIONS.map((section) => (
            <Link key={section.to} to={section.to} className={path.startsWith(section.to) ? "nav-item on" : "nav-item"}>
              <Icon name={section.icon} size={17} strokeWidth={1.5} />
              {section.label}
            </Link>
          ))}
        </nav>
        <div className="sidebar-foot">
          <span>siphon-pbx {release}</span>
        </div>
      </aside>
      <div className="content">
        {graceDismissed ? null : (
          <GraceBanner
            requirement={requirement}
            secondFactor={api.operator.secondFactor}
            onDismiss={() => setGraceDismissed(true)}
            onChanged={onSessionChanged}
          />
        )}
        <AccountContext.Provider value={account}>{page}</AccountContext.Provider>
      </div>
    </div>
  );
}
