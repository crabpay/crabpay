import {useId} from "react";
import {languages, locales, setPreference, t, themes, usePreferences} from "./i18n";
import {Icon} from "./components";

export function AccountMenu({name, email, signingOut, signOut}: {
  name: string; email: string; signingOut: boolean; signOut: () => void;
}) {
  const id = useId();
  const {locale, theme} = usePreferences();
  return <div className="account">
    <button popoverTarget={id} className="account-trigger" title={t("Preferences")}>
      <b aria-hidden="true">{Array.from(name.trim())[0]?.toUpperCase() || "C"}</b>
      <span><strong>{name}</strong><small>{email}</small></span>
      <Icon name="expand" />
    </button>
    <div id={id} popover="auto" className="account-popup" aria-label={t("Preferences")}>
      <header><strong>{name}</strong><small>{email}</small></header>
      <details name={id}>
        <summary><Icon name="globe"/>{t("Language")}<small>{languages[locales.indexOf(locale)]}</small><Icon name="next"/></summary>
        {locales.map((code, i) => <button key={code} lang={code} aria-pressed={locale === code}
          onClick={() => setPreference("language", code)}>
          {languages[i]}{locale === code && <Icon name="check"/>}
        </button>)}
      </details>
      <details name={id}>
        <summary><Icon name={theme}/>{t("Theme")}<small>{t(theme)}</small><Icon name="next"/></summary>
        {themes.map(value => <button key={value} aria-pressed={theme === value}
          onClick={() => setPreference("theme", value)}>
          <Icon name={value}/>{t(value)}{theme === value && <Icon name="check"/>}
        </button>)}
      </details>
      <footer><button disabled={signingOut} onClick={signOut}><Icon name="logout"/>{t("Sign out")}</button></footer>
    </div>
  </div>;
}
