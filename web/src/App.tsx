// Start-up and the shells. What a host shows depends on the site the server says it is: the operator
// address (creating the first operator or joining from an invite, then sign-in, then the console), an
// organisation's hostname (its invite or an invite to join it, then sign-in, then the app), or neither.
// What the app offers inside an organisation depends on the signed-in user's role (nav.ts).

import { type ReactNode, useCallback, useEffect, useRef, useState } from "react";
import { ApiError, api, whenEnrolmentRequired, whenUnauthorized } from "./api/client";
import { appPath, appUrl } from "./base";
import { afterSessionRefused } from "./sessionEnded";
import type { Me, Operator, OperatorMe, SecondFactorRequirement, SignInMethods } from "./api/types";
import { startFailure, startFor } from "./boot";
import { setBrand, useBrand } from "./brand";
import { Brand } from "./components/Brand";
import { EnrolmentRequired } from "./components/EnrolmentRequired";
import { GraceBanner } from "./components/GraceBanner";
import { Icon } from "./components/Icon";
import { LiveStatus } from "./components/LiveStatus";
import { MissingDiallingPlan } from "./components/MissingDiallingPlan";
import { HelpLinks } from "./components/HelpLinks";
import { AccountContext } from "./components/Page";
import { type Account, endSession } from "./components/SignedIn";
import { Toasts, toastError } from "./components/Toasts";
import { ViewBanner } from "./components/ViewBanner";
import { allowDirectory, clearDirectory, useDirectory } from "./directory";
import { type Locale, browserLanguages, resolveLocale, setLocale, useLocale } from "./i18n";
import { FlowEditor } from "./editor/FlowEditor";
import { accessRefusedText } from "./geo";
import { Console } from "./operator/Console";
import { OperatorJoin } from "./operator/OperatorJoin";
import { OperatorSetup } from "./operator/OperatorSetup";
import { AiProviders } from "./pages/AiProviders";
import { Calls } from "./pages/Calls";
import { LiveCalls } from "./pages/LiveCalls";
import { Recordings } from "./pages/Recordings";
import { Extensions } from "./pages/Extensions";
import { Flows } from "./pages/Flows";
import { Join } from "./pages/Join";
import { Mailboxes, MemberVoicemail } from "./pages/Mailboxes";
import { directorySource, landingFor, listedParts, navFor, offers, showsCount } from "./nav";
import { EVERYTHING, accessOf, holds, setAccess } from "./sections";
import { Prompts } from "./pages/Prompts";
import { Queues } from "./pages/Queues";
import { Schedules } from "./pages/Schedules";
import { Settings } from "./pages/Settings";
import { SetupWizard } from "./pages/Setup";
import { SignIn } from "./pages/SignIn";
import { FeatureCodes } from "./pages/FeatureCodes";
import { Toggles } from "./pages/Toggles";
import { Tokens } from "./pages/Tokens";
import { Arnacon } from "./pages/Arnacon";
import { Teams } from "./pages/Teams";
import { WhatsApp } from "./pages/WhatsApp";
import { Trunks } from "./pages/Trunks";
import { UnknownSite } from "./pages/UnknownSite";
import { Users } from "./pages/Users";
import { RecordingDelivery } from "./pages/RecordingDelivery";
import { CallRecords } from "./pages/CallRecords";
import { CdrDelivery } from "./pages/CdrDelivery";
import { Transcription } from "./pages/Transcription";
import { TranslatorPage } from "./pages/Translator";
import { VoiceBots } from "./pages/VoiceBots";
import { AnnouncementEndpoints } from "./pages/AnnouncementEndpoints";
import { You } from "./pages/You";
import { Link, match, navigate, useLocation } from "./router";
import { oidcReturn } from "./oidc";
import { isSecondFactorAsked } from "./secondFactor";
import { graceNotice, mustEnrol } from "./secondFactorStanding";
import { setViewing } from "./view";

type Boot =
  | { state: "loading" }
  | { state: "unreachable"; title: string; message: string }
  | { state: "unknown-site" }
  | { state: "organisation-disabled" }
  | { state: "access-refused"; byDeployment: boolean }
  | { state: "operator-setup"; code: string }
  | { state: "operator-signed-out"; notice?: string }
  | { state: "operator-join"; token: string }
  | { state: "operator"; operator: Operator; locale: Locale | null; requirement: SecondFactorRequirement }
  // A session whose second factor is required and missing, with its time up: the server refuses it everything
  // but enrolling, so these render the enrolment screen and nothing that loads data.
  | { state: "enrolment-operator"; operator: Operator; locale: Locale | null }
  | { state: "enrolment-user"; me: Me }
  | { state: "invite"; token: string }
  | { state: "join"; token: string }
  | { state: "signed-out"; notice?: string }
  | { state: "signed-in"; me: Me };

/** The language a screen speaks: the signed-in person's own choice, then a user's organisation's default,
 *  then what the browser asks for, then English. Before anybody signs in, only the browser has a say. */
function localeOf(boot: Boot): Locale {
  const browser = browserLanguages();
  if (boot.state === "signed-in") {
    return resolveLocale({ choice: boot.me.locale, organisationDefault: boot.me.default_locale, browser });
  }
  if (boot.state === "enrolment-user") {
    return resolveLocale({ choice: boot.me.locale, organisationDefault: boot.me.default_locale, browser });
  }
  if (boot.state === "operator" || boot.state === "enrolment-operator") return resolveLocale({ choice: boot.locale, browser });
  return resolveLocale({ browser });
}

/** Where an operator's session leads: the console, or the enrolment screen while a second factor is owed. */
export function operatorBoot(answer: OperatorMe): Boot {
  return mustEnrol(answer.second_factor)
    ? { state: "enrolment-operator", operator: answer.operator, locale: answer.locale }
    : { state: "operator", operator: answer.operator, locale: answer.locale, requirement: answer.second_factor };
}

/** Where an organisation user's session leads: the app, or the enrolment screen while a second factor is owed. */
export function organisationBoot(me: Me): Boot {
  return mustEnrol(me.user?.second_factor) ? { state: "enrolment-user", me } : { state: "signed-in", me };
}

/** Who a session probe finds signed in, or null when there is no valid session. */
async function signedInAs<T>(load: () => Promise<T>): Promise<T | null> {
  try {
    return await load();
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) return null;
    throw error;
  }
}

/** An organisation's sign-in: the ways in it allows, and why somebody sent back from its identity provider
 *  was refused. The refusal is read once and taken off the address, so a reload does not say it again. */
function OrganisationSignIn({ onSignedIn, notice }: { onSignedIn: (me: Me) => void; notice?: string }) {
  const [methods, setMethods] = useState<SignInMethods | null>(null);
  const [coming] = useState(() => oidcReturn({ pathname: appPath(window.location.pathname), search: window.location.search }));
  useEffect(() => {
    if (coming.error) window.history.replaceState(null, "", appUrl(coming.returnTo));
    // A hostname that cannot say offers the way it always was: the server refuses what it does not allow.
    api.signInMethods().then(setMethods, () => setMethods(null));
  }, [coming]);
  return (
    <SignIn
      title="Sign in"
      note="With your account for this organisation."
      signIn={async (email, password) => {
        const answer = await api.signIn(email, password);
        if (isSecondFactorAsked(answer)) return answer.second_factor;
        onSignedIn(answer);
        return null;
      }}
      completeSignIn={async (pending, step) => onSignedIn(await api.completeSignIn(pending, step))}
      passkeyOptions={api.passkeySignInOptions}
      signInWithPasskey={async (credential) => onSignedIn(await api.signInWithPasskey(credential))}
      methods={methods}
      oidcError={coming.error}
      returnTo={coming.returnTo}
      notice={notice}
    />
  );
}

export function App() {
  const [boot, setBoot] = useState<Boot>({ state: "loading" });
  const [release, setRelease] = useState("");
  // Everything the app renders follows the language: the root renders again when it changes, and so does
  // every component below it.
  useLocale();
  useEffect(() => setLocale(localeOf(boot)), [boot]);

  /** A user's language changed, theirs or their organisation's: the session keeps it, and the screen
   *  speaks whatever that now resolves to. */
  const languagesChanged = useCallback((change: Partial<Pick<Me, "locale" | "default_locale">>) => {
    setBoot((current): Boot => (current.state === "signed-in" ? { state: "signed-in", me: { ...current.me, ...change } } : current));
  }, []);

  /** Into the organisation's app as `me`. Whether the directory may load is settled here, before any page
   *  that reads it renders: a member's would only be refused. */
  const enter = useCallback((me: Me) => {
    // Nothing of the app may start for a session that can only enrol: its first calls would all be refused.
    const next = organisationBoot(me);
    if (next.state === "signed-in") {
      const access = accessOf(me);
      setAccess(access);
      allowDirectory(directorySource(me), listedParts(access));
    }
    setBoot(next);
  }, []);

  const start = useCallback(async () => {
    try {
      const status = await api.status();
      if (status.site !== "unknown") {
        setRelease(status.release);
        // The one place the brand is read: every wordmark, the colour tokens and the title follow it.
        setBrand(status.brand);
      }
      const begin = startFor(status, new URL(appPath(window.location.pathname) + window.location.search, window.location.origin));
      switch (begin.kind) {
        case "unknown-site":
          // A host that is no site is told nothing, not even what it is talking to.
          document.title = "Nothing is set up here";
          setBoot({ state: "unknown-site" });
          break;
        case "organisation-disabled":
          setBoot({ state: "organisation-disabled" });
          break;
        case "access-refused":
          setBoot({ state: "access-refused", byDeployment: begin.byDeployment });
          break;
        case "operator-setup":
          // Read once: from here on the code stays out of the address bar and the history.
          if (begin.code) window.history.replaceState(null, "", appUrl("/setup"));
          setBoot({ state: "operator-setup", code: begin.code });
          break;
        case "invite":
          window.history.replaceState(null, "", appUrl("/setup"));
          setBoot({ state: "invite", token: begin.token });
          break;
        case "join":
          // Read once: from here on the token stays out of the address bar and the history.
          window.history.replaceState(null, "", appUrl("/join"));
          setBoot({ state: "join", token: begin.token });
          break;
        case "operator-join":
          // Read once: from here on the token stays out of the address bar and the history.
          window.history.replaceState(null, "", appUrl("/join"));
          setBoot({ state: "operator-join", token: begin.token });
          break;
        case "view": {
          // Spend the link at once and drop it from the address bar and the history: it works once, and a
          // reload must not try it again. What comes back is the organisation's app with a banner on it.
          window.history.replaceState(null, "", appUrl("/flows"));
          const me = await api.enterView(begin.token);
          enter(me);
          break;
        }
        case "operator": {
          const signedIn = await signedInAs(api.operator.me);
          setBoot(signedIn ? operatorBoot(signedIn) : { state: "operator-signed-out" });
          break;
        }
        case "organisation": {
          const me = await signedInAs(api.me);
          if (me) enter(me);
          else setBoot({ state: "signed-out" });
          break;
        }
      }
    } catch (error) {
      setBoot({ state: "unreachable", ...startFailure(error) });
    }
  }, [enter]);

  useEffect(() => {
    whenUnauthorized(() => {
      clearDirectory();
      setAccess(EVERYTHING);
      // Said to somebody who was signed in only: the server answers an expired and an idle session alike.
      setBoot((current): Boot => {
        const next = afterSessionRefused(current.state);
        return next.notice === null ? { state: next.state } : { state: next.state, notice: next.notice };
      });
    });
    void start();
  }, [start]);

  // The session as the server has it now: after enrolling a factor, which lets an account in, and when a
  // requirement came in while the app was open, which sends it to the enrolment screen.
  const bootRef = useRef(boot);
  bootRef.current = boot;
  const refresh = useCallback(async () => {
    const current = bootRef.current;
    try {
      if (current.state === "operator" || current.state === "enrolment-operator") setBoot(operatorBoot(await api.operator.me()));
      else if (current.state === "signed-in" || current.state === "enrolment-user") enter(await api.me());
    } catch (error) {
      // A session that ended is the sign-in page's business (whenUnauthorized); anything else is reported.
      if (!(error instanceof ApiError && error.status === 401)) toastError(error);
    }
  }, [enter]);
  useEffect(() => {
    whenEnrolmentRequired(() => {
      const current = bootRef.current.state;
      if (current === "signed-in" || current === "operator") void refresh();
    });
  }, [refresh]);

  const signedIn = (me: Me) => {
    enter(me);
    const pathname = appPath(window.location.pathname);
    if (pathname === "/setup" || pathname === "/sign-in" || pathname === "/join") {
      navigate(landingFor(accessOf(me)), { replace: true });
    }
  };

  let body: ReactNode;
  switch (boot.state) {
    case "loading":
      body = <div className="loading">Loading…</div>;
      break;
    case "unreachable":
      body = (
        <div className="center">
          <div className="card auth-card stack">
            <h1 style={{ fontSize: 18 }}>{boot.title}</h1>
            <p className="muted" style={{ margin: 0 }}>
              {boot.message}
            </p>
            <button className="btn primary" type="button" onClick={() => void start()}>
              Try again
            </button>
          </div>
        </div>
      );
      break;
    case "unknown-site":
      body = <UnknownSite />;
      break;
    case "organisation-disabled":
      // Said plainly rather than shown as a sign-in that cannot succeed: everything here is refused while the
      // operator has the organisation disabled, and nobody in it can change that.
      body = (
        <div className="center">
          <div className="card auth-card stack">
            <h1 style={{ fontSize: 18 }}>This organisation is disabled</h1>
            <p className="muted" style={{ margin: 0 }}>
              The provider of this service has disabled it. Nobody can sign in, and its phone numbers take no calls.
              Its data is kept. Contact your provider to have it enabled again.
            </p>
          </div>
        </div>
      );
      break;
    case "access-refused":
      // Said plainly rather than shown as a sign-in that cannot succeed: the organisation's own rules refuse
      // this address, and only someone at an allowed address, or the provider, can change that.
      body = (
        <div className="center">
          <div className="card auth-card stack">
            <h1 style={{ fontSize: 18 }}>Not available from this address</h1>
            <p className="muted" style={{ margin: 0 }}>{accessRefusedText(boot.byDeployment)}</p>
          </div>
        </div>
      );
      break;
    case "operator-setup":
      // A new account has chosen no language yet.
      body = <OperatorSetup code={boot.code} onDone={() => void api.operator.me().then((answer) => setBoot(operatorBoot(answer)), toastError)} />;
      break;
    case "operator-signed-out":
      body = (
        <SignIn
          title="Operator sign-in"
          note="With the operator account of this PBX."
          notice={boot.notice}
          signIn={async (email, password) => {
            const answer = await api.operator.signIn(email, password);
            if (isSecondFactorAsked(answer)) return answer.second_factor;
            setBoot(operatorBoot(answer));
            return null;
          }}
          completeSignIn={async (pending, step) => setBoot(operatorBoot(await api.operator.completeSignIn(pending, step)))}
          passkeyOptions={api.operator.passkeySignInOptions}
          signInWithPasskey={async (credential) => setBoot(operatorBoot(await api.operator.signInWithPasskey(credential)))}
        />
      );
      break;
    case "operator-join":
      body = (
        <OperatorJoin
          token={boot.token}
          onDone={() => {
            void api.operator.me().then((answer) => setBoot(operatorBoot(answer)), toastError);
            navigate("/organisations", { replace: true });
          }}
          onSignIn={() => {
            navigate("/organisations", { replace: true });
            setBoot({ state: "operator-signed-out" });
          }}
        />
      );
      break;
    case "operator":
      body = (
        <Console
          operator={boot.operator}
          locale={boot.locale}
          requirement={boot.requirement}
          onLocale={(locale) => setBoot((current): Boot => (current.state === "operator" ? { ...current, locale } : current))}
          onSessionChanged={() => void refresh()}
          release={release}
          onSignedOut={() => setBoot({ state: "operator-signed-out" })}
        />
      );
      break;
    case "enrolment-operator":
      body = (
        <EnrolmentRequired
          subject="operator"
          name={boot.operator.name}
          email={boot.operator.email}
          secondFactor={api.operator.secondFactor}
          passkeys={api.operator.passkeys}
          signOut={api.operator.signOut}
          onSignedOut={() => setBoot({ state: "operator-signed-out" })}
          onChecked={refresh}
        />
      );
      break;
    case "enrolment-user":
      body = (
        <EnrolmentRequired
          subject="organisation"
          name={boot.me.user?.name ?? ""}
          email={boot.me.user?.email ?? ""}
          secondFactor={api.secondFactor}
          passkeys={api.passkeys}
          signOut={api.signOut}
          onSignedOut={() => setBoot({ state: "signed-out" })}
          onChecked={refresh}
        />
      );
      break;
    case "invite":
      body = <SetupWizard token={boot.token} onDone={signedIn} onSignIn={() => setBoot({ state: "signed-out" })} />;
      break;
    case "join":
      body = <Join token={boot.token} onDone={signedIn} onSignIn={() => setBoot({ state: "signed-out" })} />;
      break;
    case "signed-out":
      body = <OrganisationSignIn onSignedIn={signedIn} notice={boot.notice} />;
      break;
    case "signed-in":
      body = (
        <Shell
          me={boot.me}
          release={release}
          onLanguages={languagesChanged}
          onSessionChanged={() => void refresh()}
          onSignedOut={() => {
            clearDirectory();
            setAccess(EVERYTHING);
            setBoot({ state: "signed-out" });
          }}
        />
      );
      break;
  }
  return (
    <>
      {body}
      <Toasts />
    </>
  );
}

function Shell({
  me,
  release,
  onLanguages,
  onSessionChanged,
  onSignedOut,
}: {
  me: Me;
  release: string;
  onLanguages: (change: Partial<Pick<Me, "locale" | "default_locale">>) => void;
  /** The session's standing may have changed (a second factor was set up): read it again. */
  onSessionChanged: () => void;
  onSignedOut: () => void;
}) {
  const { path } = useLocation();
  const directory = useDirectory();
  // Every hook this component has runs before the full-screen editor is returned below. React counts
  // hooks per component, so one left on the other side of that return would be skipped whenever a flow
  // is open and run again when it closes, which is an error, not a warning: the app blanks.
  const [menuOpen, setMenuOpen] = useState(false);
  const [graceDismissed, setGraceDismissed] = useState(false);
  const brand = useBrand();
  const viewing = me.view ?? null;
  // An operator acting as the organisation reads as an administrator does (accessOf).
  const access = accessOf(me);

  // A page the user is not offered, by its address or a stale link, goes to where they open: the API
  // would refuse everything on it anyway.
  useEffect(() => {
    if (path === "/" || !offers(access, path)) navigate(landingFor(access), { replace: true });
    // `access` is rebuilt on each render from `me`, which is what changes.
  }, [path, me]);
  // Tell every page who is acting as this organisation, so a carved-out control shows as unavailable
  // rather than failing when it is pressed. The API refuses either way; this is what makes it legible.
  useEffect(() => {
    setViewing(viewing);
    return () => setViewing(null);
  }, [viewing]);

  // An operator acting as the organisation has no account in it, so there is no account panel: a password,
  // a second factor and passkeys all belong to a user, and every one of those calls is refused. The way out
  // is in the banner instead, which is on every page for exactly that reason.
  const user = me.user;
  const account: Account | null = user
    ? {
        name: user.name,
        email: user.email,
        signOut: api.signOut,
        changePassword: api.changePassword,
        secondFactor: api.secondFactor,
        passkeys: api.passkeys,
        language: {
          chosen: me.locale,
          automatic: "user",
          choose: async (locale) => onLanguages({ locale: (await api.setLocale(locale)).locale }),
        },
        onSignedOut,
      }
    : null;
  const leave = () => void endSession(api.signOut, onSignedOut);
  const viewBanner = viewing ? <ViewBanner viewing={viewing} organisation={me.organisation.name} onLeave={leave} /> : null;
  // While a required second factor is still owed but its grace has not run out: never for an operator's view,
  // which has no account in the organisation.
  const graceBanner =
    user && !graceDismissed && graceNotice(user.second_factor) !== null ? (
      <GraceBanner
        requirement={user.second_factor}
        secondFactor={api.secondFactor}
        onDismiss={() => setGraceDismissed(true)}
        onChanged={onSessionChanged}
      />
    ) : null;
  const banner =
    viewBanner || graceBanner ? (
      <>
        {viewBanner}
        {graceBanner}
      </>
    ) : null;

  // Full screen, without the sidebar, so the editor carries the account in its own top bar.
  const editor = match("/flows/:id", path);
  if (editor?.id && holds(access, "flows")) return <FlowEditor id={editor.id} key={editor.id} account={account} banner={banner} />;

  const sections = navFor(access);

  let page: ReactNode;
  // A page this user is not offered renders nothing while the redirect above moves them: its first effects
  // would call routes the API refuses.
  if (path !== "/" && !offers(access, path)) page = null;
  else if (path.startsWith("/you") && account) page = <You me={me} account={account} />;
  else if (path === "/calls/live") page = <LiveCalls member={!access.administrator} />;
  else if (path.startsWith("/calls")) page = <Calls member={!access.administrator} />;
  else if (path.startsWith("/call-records")) page = <CallRecords />;
  else if (path.startsWith("/recordings")) page = <Recordings />;
  else if (path.startsWith("/voicemail")) page = holds(access, "mailboxes") ? <Mailboxes /> : <MemberVoicemail />;
  else if (path.startsWith("/flows")) page = <Flows />;
  else if (path.startsWith("/schedules")) page = <Schedules />;
  else if (path.startsWith("/overrides")) page = <Toggles />;
  else if (path.startsWith("/feature-codes")) page = <FeatureCodes />;
  else if (path.startsWith("/extensions")) page = <Extensions />;
  else if (path.startsWith("/queues")) page = <Queues />;
  else if (path.startsWith("/users")) page = <Users me={me} />;
  else if (path.startsWith("/prompts")) page = <Prompts />;
  else if (path.startsWith("/trunks")) page = <Trunks />;
  else if (path.startsWith("/teams")) page = <Teams />;
  else if (path.startsWith("/whatsapp")) page = <WhatsApp />;
  else if (path.startsWith("/arnacon")) page = <Arnacon />;
  else if (path.startsWith("/ai-providers")) page = <AiProviders />;
  else if (path.startsWith("/voice-bots")) page = <VoiceBots />;
  else if (path.startsWith("/announcement-endpoints")) page = <AnnouncementEndpoints />;
  else if (path.startsWith("/transcription")) page = <Transcription />;
  else if (path.startsWith("/translator")) page = <TranslatorPage />;
  else if (path.startsWith("/recording-delivery")) page = <RecordingDelivery />;
  else if (path.startsWith("/cdr-delivery")) page = <CdrDelivery />;
  else if (path.startsWith("/tokens")) page = <Tokens />;
  else if (path.startsWith("/settings"))
    page = <Settings me={me} onDefaultLocale={(default_locale) => onLanguages({ default_locale })} />;
  else page = holds(access, "flows") ? <Flows /> : <MemberVoicemail />;

  return (
    <div className={menuOpen ? "shell menu-open" : "shell"}>
      <button
        className="menu-toggle"
        type="button"
        aria-label={menuOpen ? "Close menu" : "Open menu"}
        aria-expanded={menuOpen}
        onClick={() => setMenuOpen((open) => !open)}
      >
        <svg width="20" height="20" viewBox="0 0 20 20" aria-hidden="true">
          {menuOpen ? (
            <path d="M5 5l10 10M15 5L5 15" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />
          ) : (
            <path d="M3 6h14M3 10h14M3 14h14" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />
          )}
        </svg>
      </button>
      <button className="scrim" type="button" aria-label="Close menu" onClick={() => setMenuOpen(false)} />
      <aside className="sidebar">
        <Brand layout="sidebar" tag={me.organisation.name} tagTitle={me.organisation.name} />
        <nav className="nav" aria-label="Main" onClick={() => setMenuOpen(false)}>
          {sections.map((section) => (
            <div key={section.label} style={{ display: "contents" }}>
              <div className="nav-label">{section.label}</div>
              {section.entries.map((entry) => (
                <Link key={entry.to} to={entry.to} className={path.startsWith(entry.to) ? "nav-item on" : "nav-item"}>
                  <Icon name={entry.icon} size={17} strokeWidth={1.5} />
                  {entry.label}
                  {entry.count !== undefined && directory.loaded && showsCount(access, entry) ? <span className="count">{directory[entry.count].length}</span> : null}
                </Link>
              ))}
            </div>
          ))}
        </nav>
        <div className="sidebar-foot">
          <HelpLinks />
          {holds(access, "settings") ? <LiveStatus /> : null}
          {brand.show_release ? (
            <span>
              {brand.product_name} {release}
            </span>
          ) : null}
        </div>
      </aside>
      <div className="content">
        {banner}
        <MissingDiallingPlan reads={holds(access, "settings")} path={path} />
        <AccountContext.Provider value={account}>{page}</AccountContext.Provider>
      </div>
    </div>
  );
}
