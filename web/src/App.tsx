import {AccountMenu} from "./Preferences";
import {t, usePreferences} from "./i18n";
import { useEffect, useMemo, useState } from "react";
import { ApiError, createApi, errorMessage, type Api, type Session } from "./api";
import { Refresh, Form, Wordmark } from "./components";
import { Addresses } from "./pages/Addresses";
import { ApiKeys } from "./pages/ApiKeys";
import { Overview } from "./pages/Overview";
import { Orders } from "./pages/Orders";
import { Settings } from "./pages/Settings";
import { Webhooks } from "./pages/Webhooks";

const pages = {
  overview: {title: "Overview", label: "Overview", View: Overview},
  orders: {title: "Orders", label: "Orders", View: Orders},
  settings: {title: "Settings", label: "Settings", View: Settings},
  addresses: {title: "Receiving addresses", label: "Addresses", View: Addresses},
  webhooks: {title: "Webhooks", label: "Webhooks", View: Webhooks},
  keys: {title: "API keys", label: "API keys", View: ApiKeys},
};
type PageName = keyof typeof pages;
const navigation: {label: string; pages: PageName[]}[] = [
  {label: "Workspace", pages: ["overview", "orders", "addresses"]},
  {label: "Developers", pages: ["keys", "webhooks"]},
  {label: "Management", pages: ["settings"]},
];

const navIcons: Record<PageName, string> = {
  overview: "M3 3h7v7H3z M14 3h7v7h-7z M3 14h7v7H3z M14 14h7v7h-7z",
  orders: "M5 3h14v18l-3-2-4 2-4-2-3 2z M9 8h6m-6 5h4",
  addresses: "M3 3h6v6H3z M15 3h6v6h-6z M3 15h6v6H3z M15 15h2v2h4v4m-6-1v1",
  keys: "M14 13a6 6 0 1 0-3-3L3 18v3h4v-3h3v-2z M17 7h.1",
  webhooks: "M8 5 2 12l6 7M16 5l6 7-6 7M14 3l-4 18",
  settings: "M3 7h4m5 0h9M3 17h9m5 0h4 M12 7a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0M17 17a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0",
};

function readPage(): PageName {
  const key = location.hash.slice(1) || location.pathname.split("/").filter(Boolean)[1] || "overview";
  if (key === "payments") return "orders";
  return Object.hasOwn(pages, key) ? key as PageName : "overview";
}

const anonymousApi = createApi();
const registrationOpen =
  document.querySelector('meta[name="crabpay-registration"]')?.getAttribute("content") === "true"
  || import.meta.env.DEV;

export function App() {
  usePreferences();
  const [menu, setMenu] = useState(false);
  const [session, setSession] = useState<Session | null>();
  const [sessionError, setSessionError] = useState("");
  const [sessionAttempt, setSessionAttempt] = useState(0);
  const [active, setActive] = useState(readPage);

  const [refresh, setRefresh] = useState(0);
  const [notice, setNotice] = useState("");
  const [signingOut, setSigningOut] = useState(false);
  const [logoutError, setLogoutError] = useState("");

  const api: Api = useMemo(() => {
    const authenticated = createApi(session?.csrf_token);
    return async <T,>(...args: Parameters<Api>) => {
      try { return await authenticated<T>(...args); }
      catch (error) {
        if (error instanceof ApiError && error.status === 401 && !args[1]?.publicRoute) setSession(null);
        throw error;
      }
    };
  }, [session?.csrf_token]);

  useEffect(() => {
    let active = true;
    anonymousApi<Session>("/session").then(
      current => { if (active) setSession(current); },
      error => {
        if (!active) return;
        if (!(error instanceof ApiError && error.status === 401)) setSessionError(errorMessage(error));
        setSession(null);
      },
    );
    return () => { active = false; };
  }, [sessionAttempt]);

  useEffect(() => {
    const update = () => { setActive(readPage()); setNotice(""); setMenu(false); };
    window.addEventListener("popstate", update);
    window.addEventListener("hashchange", update);
    return () => {
      window.removeEventListener("popstate", update);
      window.removeEventListener("hashchange", update);
    };
  }, []);

  if (session === undefined) return <main className="entry"><p role="status">{t("Loading…")}</p></main>;
  if (!session) return <SignIn error={sessionError} retry={() => {
    setSessionError(""); setSession(undefined); setSessionAttempt(value => value + 1);
  }} signedIn={current => {
    setSessionError(""); setLogoutError(""); setNotice(""); setSession(current);
  }} />;

  const page = pages[active];
  const updated = (message = "") => { setNotice(message); setRefresh(count => count + 1); };
  return <div className="workspace">
    <aside className={"sidebar" + (menu ? " expanded" : "")}>
      <div className="sidebar-head">
        <Wordmark />
        <button className="menu-toggle subtle" aria-expanded={menu} aria-controls="workspace-menu" onClick={() => setMenu(!menu)}>
          {menu ? t("Close") : t("Menu")}
        </button>
      </div>
      <div className="sidebar-content" id="workspace-menu">
      <nav aria-label={t("Merchant dashboard")}>
        {navigation.map(group => <div className="nav-group" key={group.label}>
          {group.label === "Developers" && <span className="nav-label">{t(group.label)}</span>}
          {group.pages.map(key => {
            const url = key === "overview" ? "/dashboard" : "/dashboard/" + key;
            return <a key={key} href={url} aria-current={key === active ? "page" : undefined} onClick={event => {
              if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
              event.preventDefault();
              if (location.pathname + location.search + location.hash !== url) history.pushState(null, "", url);
              setNotice("");
              setActive(key);
              setMenu(false);
              if (key === "orders") window.dispatchEvent(new Event("orderschange"));
            }}>
              <svg aria-hidden="true" width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round"><path d={navIcons[key]} /></svg>
              {t(pages[key].label)}
            </a>;
          })}
        </div>)}
      </nav>
      <AccountMenu name={session.merchant.name} email={session.user.email} signingOut={signingOut}
        signOut={async () => {
          setSigningOut(true);
          setLogoutError("");
          try { await api("/session", {method: "DELETE"}); setSession(null); }
          catch (error) { setLogoutError(errorMessage(error)); }
          finally { setSigningOut(false); }
        }} />
      </div>
    </aside>
    <main className="main">
      {session.demo && <div className="demo-banner">{t("Demo mode · All transfers are simulated.")}</div>}
      {active !== "overview" && active !== "orders" && <header className="page-header">
        <h1>{t(page.title)}</h1>
        <Refresh onClick={() => updated()} />
      </header>}
      {notice && <p className="notice" role="status">{t(notice)}</p>}
      {logoutError && <p className="error" role="alert">{logoutError}</p>}
      <page.View key={active} account={{merchant: session.merchant, user: session.user}} api={api} demo={session.demo} refresh={refresh} updated={updated} />
    </main>
  </div>;
}

function SignIn({signedIn, retry, error}: {signedIn: (session: Session) => void; retry: () => void; error: string}) {
  const [register, setRegister] = useState(false);
  return <main className="entry"><div className="entry-card">
    <Wordmark />
    <h1>{register ? t("Create merchant account") : t("Merchant sign in")}</h1>
    <p>{t("Access your payments, addresses, and integrations.")}</p>
    {error && <div className="error" role="alert">{error} <button onClick={retry}>{t("Retry")}</button></div>}
    <Form key={String(register)} action={register ? t("Create account") : t("Sign in")} submit={async values => {
      const credentials = {email: String(values.get("email")), password: String(values.get("password"))};
      if (register) {
        await anonymousApi("/merchants", {method: "POST", data: {...credentials, name: String(values.get("name"))}});
      }
      signedIn(await anonymousApi<Session>("/session", {method: "POST", data: credentials}));
    }}>
      {register && <label>{t("Merchant name")}<input name="name" autoComplete="organization" maxLength={128} required /></label>}
      <label>{t("Email address")}<input type="email" name="email" autoComplete="username" required /></label>
      <label>{t("Password")}<input type="password" name="password" autoComplete={register ? "new-password" : "current-password"}
        minLength={register ? 12 : undefined} required /></label>
    </Form>
    {registrationOpen && <button className="link" onClick={() => setRegister(!register)}>
      {register ? t("Back to sign in") : t("Create merchant account")}
    </button>}
  </div></main>;
}
