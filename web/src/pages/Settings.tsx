import {currencyChoices, decimalPrice, fixedRate, groupedQuotes, paymentPairs, quoteState, type QuoteSetting, type Rates} from "../rates";
import {locale, t} from "../i18n";
import { restoreGuide } from "./Setup";
import { useCallback, useEffect, useState } from "react";
import { formatTime, networks, type Health, type Inventory, type Network, type PricingCurrency } from "../api";
import { Dialog, Copy, Details, Form, Panel, ResourceMessage, SelectField, Status, Table, TextField, useResource, type PageProps } from "../components";

interface Branding {
  display_name: string; logo_url: string; brand_color: string; reminder: string;
  support_url: string; terms_url: string; privacy_url: string; auto_return: boolean;
}

// The stored fraction is tokens per currency unit. Display the inverse.
function unitPrice(row: QuoteSetting, checked: string) {
  const fixed = row.mode === "fixed";
  const num = fixed ? row.rate_num : row.market_num;
  const den = fixed ? row.rate_den : row.market_den;
  const status = quoteState(row.as_of, checked);
  if (!fixed && (status !== "Ready" || !num || !den)) {
    const label = status === "Expired" ? "Expired" : row.refresh_status === "failed" ? "Refresh failed" :
      row.refresh_status === "missing_key" ? "API key required" : row.refresh_status === "ok" ? "No quote" : "Waiting for quote";
    return <span className="pill warn">{t(label)}</span>;
  }
  if (!num || !den) return t("No quote");
  const {text,exact} = decimalPrice(num, den);
  const price = text === "0" ? "< 0.000000000000000001" : (exact ? "= " : "≈ ") + text;
  return <strong className="table-amount">1 {row.asset} {price} {row.currency.toUpperCase()}</strong>;
}

interface RateDraft {
  currency: string;
  asset: string;
  targets: Network[];
  snapshot: Rates;
}

function quoteRows(rates: Rates, demo: boolean, edit: (draft: RateDraft) => void) {
  return [...groupedQuotes(rates, demo)].map(([key, {row, networks: targets}]) => {
    const chains = targets.map(network => networks[network]).join(" · ");
    return {key, cells: [row.currency.toUpperCase(), row.asset, unitPrice(row, rates.checked_at),
      chains, row.mode === "fixed" ? t("Fixed") : "CoinGecko", formatTime(row.as_of),
      <button className="link" aria-label={[t("Edit"), row.currency.toUpperCase(), row.asset, chains].join(" ")}
        onClick={() => edit({currency: row.currency, asset: row.asset, targets, snapshot: rates})}>{t("Edit")}</button>]};
  });
}

interface Node {
  network: Network;
  priority: number;
  status: string;
  checked_at: number | null;
}

interface Telegram {
  enabled: boolean;
  chat_id: string | null;
}

const modes: [string, string][] = [["default", "Default"], ["fixed", "Fixed"], ["automatic", "Automatic (CoinGecko)"]];

const sections = ["General", "Checkout", "Payment methods", "Exchange rates", "Notifications", "Network health"];

const sectionIds = ["general", "checkout", "methods", "rates", "notifications", "health"];
function selectedSection() {
  const id = new URLSearchParams(location.search).get("section") ?? "";
  return sections[sectionIds.indexOf(id)] ?? "Checkout";
}

function AccountActions({api,updated}: Pick<PageProps, "api" | "updated">) {
  const [action,setAction] = useState<"password" | "sessions">();
  const close = () => setAction(undefined);
  const password = action === "password";
  const title = password ? "Change password" : "Sign out other sessions";
  return <div className="toolbar">
    <button onClick={() => setAction("password")}>{t("Change password")}</button>
    <button onClick={() => setAction("sessions")}>{t("Sign out other sessions")}</button>
    {action && <Dialog title={title} close={close}>
      <Form action={title} submit={async values => {
        if (password) {
          const next = String(values.get("new"));
          if (next === values.get("current")) throw new Error("Choose a different password.");
          if (next !== values.get("confirm")) throw new Error("Passwords do not match.");
          await api("/account/password", {method:"POST", data:{current_password:values.get("current"),new_password:next}});
        } else await api("/account/other_sessions", {method:"DELETE"});
        close();
        updated(password ? "Password changed. Other sessions signed out." : "Other sessions signed out.");
      }}>
        <p>{t("You will stay signed in on this device. Other sessions will end.")}</p>
        {password && <>
          <label>{t("Current password")}<input type="password" autoComplete="current-password" name="current" required/></label>
          <label>{t("New password")}<input type="password" autoComplete="new-password" name="new" required minLength={12}/></label>
          <small>{t("Use 12 to 256 characters.")}</small>
          <label>{t("Confirm password")}<input type="password" autoComplete="new-password" name="confirm" required minLength={12}/></label>
        </>}
      </Form>
    </Dialog>}
  </div>;
}

function Availability({api, refresh, currency, receiving, demo}: Pick<PageProps,"api"|"refresh"|"demo"> & {
  currency: string; receiving: Record<string,boolean>;
}) {
  const load = useCallback(() => Promise.all([
    api<{data: Health[]}>("/network_health"), api<{data: Inventory[]}>("/address_inventory"),
    api<{network: Network; asset: string; available: boolean}[]>("/receiving_options?currency=" + currency)
  ]), [api,currency]);
  const {data,error} = useResource(load,refresh,30000);
  if (!data || error) return <ResourceMessage error={error}/>;
  const [health,stock,options] = data;
  return <Table headers={["Network and token","Payment availability"]} empty="No addresses"
    rows={paymentPairs(demo).map(([id,label]) => {
      const [network,asset] = id.split("/");
      const chain = health.data.find(row => row.network === network);
      const option = options.find(row => row.network === network && row.asset === asset);
      const reason = !receiving[id] ? "Disabled" : !chain?.configured ? "Not configured" :
        chain.stalled ? "Scan stalled" : !chain.ready ? "Initializing" :
        chain.simulated && asset === "TRX" ? "Unavailable in demo" :
        !stock.data.some(row => row.network === network && row.available) ? "No addresses" :
        !option?.available ? "Rate unavailable" : "Ready";
      return {key:id,cells:[label, <span className={reason === "Ready" ? "pill good" : "pill"}>{t(reason)}</span>]};
    })}/>;
}

function CurrencyPicker({currencies, enabled, close, save}: {
  currencies: PricingCurrency[]; enabled: Set<string>; close: () => void;
  save: (changes: Record<string,boolean>) => Promise<void>;
}) {
  const [search, setSearch] = useState("");
  // Keep the original selection stable while the quotes poll in the background.
  const [initial] = useState(() => new Set(enabled));
  const [selected, setSelected] = useState(() => new Set(initial));
  const codes = currencies.map(row => row.currency);
  const changes = Object.fromEntries(codes.filter(code => code !== "usdc" && initial.has(code) !== selected.has(code))
    .map(code => [code, selected.has(code)]));
  const results = currencyChoices(codes, initial, search, locale);
  return <Dialog title="Manage currencies" close={close}>
    <Form action="Save currencies" disabled={!Object.keys(changes).length} submit={() => save(changes)}>
      <input type="search" onKeyDown={event => { if (event.key === "Enter") event.preventDefault(); }} placeholder={t("Search by currency or code")} aria-label={t("Search by currency or code")}
        value={search} onChange={event => setSearch(event.target.value)} />
      <div className="currency-list" role="group" aria-label={t("Pricing currencies")}>
        {results.map(({code,name}) => <label key={code} className="check">
          <input type="checkbox" checked={selected.has(code)} onChange={event => {
            const next = new Set(selected);
            if (event.target.checked) next.add(code); else next.delete(code);
            setSelected(next);
          }} />
          <b>{code.toUpperCase()}</b><span>{name}</span>
        </label>)}
        {!results.length && <p className="empty">{t("No matching currencies")}</p>}
      </div>
      <small>{t("Enable a currency to use CoinGecko for all receiving options. Fixed rates are preserved when you turn a currency off and back on.")}</small>
    </Form>
  </Dialog>;
}

export function Settings({api, refresh, updated, demo, account}: PageProps) {
  const [section, setSection] = useState(selectedSection);
  useEffect(() => {
    const change = () => setSection(selectedSection());
    window.addEventListener("popstate",change);
    return () => window.removeEventListener("popstate",change);
  }, []);
  function select(name: string) {
    if (name === section) return;
    history.pushState(null,"","/dashboard/settings?section=" + sectionIds[sections.indexOf(name)]);
    setSection(name);
  }
  const load = useCallback(() => Promise.all([
    api<Telegram>("/telegram"), api<{data: Node[]}>("/rpc_nodes"),
    api<{data: PricingCurrency[]}>("/pricing_currencies"), api<Branding>("/checkout_branding"),
  ]), [api]);
  const {data, error} = useResource(load, refresh);
  const loadRates = useCallback(() => api<Rates>("/quote_rates"), [api]);
  const [reload, setReload] = useState(0);
  const {data: rates, error: rateError} = useResource(loadRates, refresh + reload, section === "Exchange rates" ? 15000 : 0);
  const [currency, setCurrency] = useState("usd");
  const pairs = paymentPairs(demo);
  const [managing, setManaging] = useState(false);
  const [editing, setEditing] = useState<RateDraft>();
  if (!data) return <ResourceMessage error={error} />;
  if (!rates) return <><ResourceMessage error={rateError} />{rateError &&
    <button onClick={() => setReload(n => n + 1)}>{t("Refresh")}</button>}</>;
  const [telegram, nodes, currencies, brand] = data;
  const enabled = new Set(rates.data.filter(row => row.enabled).map(row => row.currency));
  const options = currencies.data.filter(row => row.currency === "usdc" || enabled.has(row.currency));
  const selected = options.some(row => row.currency === currency) ? currency : "usdc";

  return <>
    <nav className="section-switch" aria-label={t("Settings sections")}>
      {sections.map(name => <button key={name} aria-pressed={section === name} onClick={() => select(name)}>{t(name)}</button>)}
    </nav>
    {error && <p role="alert" className="error">{error}</p>}
    {rateError && <div role="alert" className="error toolbar">
      {t("Could not refresh rates. Showing the last saved data.")}
      <button onClick={() => setReload(n => n + 1)}>{t("Retry")}</button>
    </div>}
    <div hidden={section !== "General"}>
      <Panel title="Account">
        <Details rows={[
          ["Merchant", account?.merchant.name],
          ["Merchant ID", account && <><code>{account.merchant.id}</code> <Copy value={account.merchant.id} /></>],
          ["Signed in as", account?.user.email],
          ["Environment", demo ? t("Demo") : t("Live")],
        ]} />
        <AccountActions api={api} updated={updated}/>
        {account && <button onClick={() => restoreGuide(account.merchant.id)}>{t("Show setup guide")}</button>}
        <p className="small">{t("Use Checkout to change the name buyers see.")}</p>
      </Panel>
    </div>
    <div hidden={section !== "Checkout"}>
      <Appearance key={JSON.stringify(brand)} brand={brand} api={api} updated={updated} fallback={account?.merchant.name || t("Merchant")} />
    </div>
    <div hidden={section !== "Payment methods"}>
    <Panel title="Checkout payment methods">
      <div className="panel-form">
        <Form key={JSON.stringify(rates.receiving)} action="Save payment methods" submit={async values => {
          const selected = new Set(values.getAll("method"));
          const changes = Object.fromEntries(pairs.filter(([id]) => selected.has(id) !== rates.receiving[id])
            .map(([id]) => [id, selected.has(id)]));
          await api("/receiving_options", {method:"PATCH", data:changes});
          updated("Payment methods saved.");
        }}>
          <p>{t("Buyers see enabled tokens with an available address, a ready network and a valid rate.")}</p>
          <fieldset className="method-grid"><legend>{t("Network and token")}</legend>
            {pairs.map(([id, label]) => <label className="check" key={id}>
              <input type="checkbox" role="switch" name="method" value={id} defaultChecked={rates.receiving[id]} />{label}
            </label>)}
          </fieldset>
        </Form>
      </div>
    </Panel>
    {section === "Payment methods" && <Panel title="Payment availability" actions={
      <select aria-label={t("Order currency")} value={selected} onChange={event => setCurrency(event.target.value)}>
        {options.map(({currency}) => <option key={currency} value={currency}>{currency.toUpperCase()}</option>)}
      </select>}>
      <p className="hint">{t("Based on saved settings and the selected order currency.")}</p>
      <Availability demo={demo} api={api} refresh={refresh} receiving={rates.receiving} currency={selected}/>
    </Panel>}
    </div>
    <div hidden={section !== "Exchange rates"}>
    <Panel title="Pricing currencies">
      <div className="currency-strip">
        {options.filter(option => option.currency !== "usdc").map(({currency: code}) =>
          <span key={code}>{code.toUpperCase()}</span>)}
        <button className="link" onClick={() => setManaging(true)}>{enabled.size ? t("Manage currencies") : "+ " + t("Add currency")}</button>
      </div>
      <small>{t("USDC pricing is always enabled.")}</small>
    </Panel>
    {managing && <CurrencyPicker currencies={currencies.data} enabled={enabled} close={() => setManaging(false)}
      save={async changes => {
        await api("/quote_rates", {method: "PATCH", data: {changes}});
        setManaging(false);
        updated("Pricing currencies saved.");
      }} />}
    <Panel title="Exchange rates" actions={<>
      <small aria-live="polite">{t("Checked at {time}", {time: new Date(rates.checked_at).toLocaleTimeString(locale)})}</small>
      <button onClick={() => setReload(n => n + 1)}>{t("Refresh")}</button>
      <button onClick={() => setEditing({currency: selected, asset: "USDC", targets: ["base"], snapshot: rates})}>{t("Set exchange rate")}</button>
    </>}>
      <p className="hint">{t("Refresh loads saved quotes. The worker requests market rates every minute.")}</p>
      <Table headers={["Order currency", "Asset", "Exchange rate", "Network", "Rate source", "Updated", "Actions"]}
        rows={quoteRows(rates, demo, setEditing)} empty="No custom exchange rates." />
      <details className="more-options"><summary>{t("Automatic (CoinGecko)")}</summary>
        <p className="hint">{demo ? t("Demo requests live rates every minute. If public requests fail, configure a CoinGecko key on the worker.") : t("Automatic rates require a CoinGecko key on the worker. Only options with a current rate appear at checkout.")}</p>
      </details>
    </Panel>
    {editing && <RateEditor initial={editing} demo={demo} close={() => setEditing(undefined)}
      save={async data => {
        await api("/quote_rates", {method: "PUT", data});
        setEditing(undefined);
        updated("Exchange rate settings saved.");
      }} />}
    </div>
    <div hidden={section !== "Notifications"}>
    <Panel title="Telegram notifications">
      {demo ? <p className="empty">{t("Telegram delivery is disabled in demo mode.")}</p> : <div className="panel-form">
        {telegram.enabled && <p>{t("Payment receipts are sent to chat")} <code>{telegram.chat_id}</code>.</p>}
        <Form key={String(refresh)} action={telegram.enabled ? t("Update Telegram settings") : t("Enable Telegram")} submit={async values => {
          await api("/telegram", {method: "PUT", data: {
            bot_token: String(values.get("bot_token")), chat_id: String(values.get("chat_id")),
          }});
          updated("Telegram settings saved.");
        }}>
          <label>{t("Bot token")}<input name="bot_token" type="password" maxLength={128} autoComplete="off" required /></label>
          <TextField label="Numeric chat ID" name="chat_id" value={telegram.chat_id || ""} required />
        </Form>
        {telegram.enabled && <Form destructive action="Disable Telegram" submit={async () => {
          await api("/telegram", {method: "DELETE"});
          updated("Telegram notifications disabled.");
        }} />}
      </div>}
    </Panel>
    </div>
    <div hidden={section !== "Network health"}>
    <Panel title="RPC nodes" actions={<a className="button" href="/dashboard/v1/diagnostics">{t("Download diagnostics")}</a>}>
      <p className="panel-form">{t("Set the primary and fallback RPC endpoints in the Worker configuration.")}</p>
      <Table headers={["Network", "Node", "Status", "Last checked"]} empty="No RPC nodes are configured."
        rows={nodes.data.map(node => ({key: node.network + node.priority,
          cells: [networks[node.network], node.priority === 0 ? t("Primary") : t("Fallback") + " " + node.priority,
            <Status value={node.status} />, formatTime(node.checked_at)],
        }))} />
    </Panel>
    </div>
  </>;
}

function RateEditor({initial, demo, close, save}: {
  initial: RateDraft; demo: boolean; close: () => void; save: (values: object) => Promise<void>;
}) {
  const [currency, setCurrency] = useState(initial.currency);
  const [asset, setAsset] = useState(initial.asset);
  const pairs = paymentPairs(demo);
  const assets = [...new Set(pairs.map(([id]) => id.split("/")[1]))];
  const currencies = new Set(["usdc", ...initial.snapshot.data.filter(row => row.enabled).map(row => row.currency)]);
  const available = pairs.filter(([id]) => id.endsWith("/" + asset)).map(([id]) => id.split("/")[0] as Network);
  const targets = currency === initial.currency && asset === initial.asset ? initial.targets : [available[0]];
  const rows = initial.snapshot.data.filter(row => row.enabled && row.currency === currency && row.asset === asset);
  return <Dialog title="Set exchange rate" close={close}>
    <div className="panel-form">
      <div className="filter-fields">
        <label>{t("Order currency")}<select value={currency} onChange={event => setCurrency(event.target.value)}>
          {[...currencies].sort().map(code => <option key={code} value={code}>{code.toUpperCase()}</option>)}
        </select></label>
        <label>{t("Asset")}<select value={asset} onChange={event => setAsset(event.target.value)}>
          {assets.map(code => <option key={code}>{code}</option>)}
        </select></label>
      </div>
      <RateForm key={currency + asset} currency={currency} asset={asset} targets={targets} available={available}
        rows={rows} save={save} />
    </div>
  </Dialog>;
}

function RateForm({currency, asset, targets, available, rows, save}: {
  currency: string; asset: string; targets: Network[]; available: Network[];
  rows: QuoteSetting[]; save: (values: object) => Promise<void>;
}) {
  const fiat = currency !== "usdc";
  const [chosen, setChosen] = useState(targets);
  const active = rows.find(row => row.network === targets[0]);
  const [mode, setMode] = useState(active?.mode ?? "default");
  const current = active?.rate_num && active.rate_den ? decimalPrice(active.rate_num, active.rate_den) : null;
  const [price, setPrice] = useState(current?.text ?? "");
  const submit = (rate: object) => save({currency, asset, networks: chosen, rate});
  return <Form action="Save exchange rate" disabled={!chosen.length} submit={async values => {
    if (mode !== "fixed") return submit({mode});
    const input = String(values.get("price"));
    // Preserve an existing non-terminating fraction when the display has not been edited.
    const rate = current && input === current.text && active?.rate_num && active.rate_den
      ? {rate_num: active.rate_num, rate_den: active.rate_den} : fixedRate(input);
    if (!rate) throw new Error("Enter a positive exchange rate with up to 18 decimal places.");
    await submit({mode, ...rate});
  }}>
    <fieldset className="rate-targets"><legend>{t("Apply to networks")}</legend>
      {available.map(network => {
        const row = rows.find(item => item.network === network);
        const price = row?.rate_num && row.rate_den ? decimalPrice(row.rate_num,row.rate_den) : null;
        return <label className="check" key={network}>
          <input type="checkbox" checked={chosen.includes(network)} onChange={event => {
            setChosen(event.target.checked ? [...chosen, network] : chosen.filter(id => id !== network));
          }} />
          {networks[network]}{asset === "USDT" && network === "base" ? " · Bridged USDT" : ""}
          <small>{price ? (price.exact ? "" : "≈ ") + price.text + " " + currency.toUpperCase() :
            row ? "CoinGecko" : t(fiat ? "Off for this option" : "Default")}</small>
        </label>;
      })}
      <small>{t("Only checked networks will be updated.")}</small>
    </fieldset>
    <label>{t("Rate source")}<select value={mode} onChange={event => setMode(event.target.value)}>
      {modes.map(([value, text]) => <option key={value} value={value}>{fiat && value === "default" ? t("Off for this option") : t(text)}</option>)}
    </select></label>
    {mode === "fixed" && <label>{t("Exchange rate")}
      <span className="fixed-price">1 {asset} =
        <input name="price" inputMode="decimal" maxLength={38} value={price} onChange={event => setPrice(event.target.value)} required />
        {currency.toUpperCase()}
      </span>
      {current && !current.exact && <small>{t("Rounded for display. The original rate is kept until you edit it.")}</small>}
    </label>}
  </Form>;
}

function Appearance({brand, api, updated, fallback}: Pick<PageProps, "api" | "updated"> & {brand: Branding; fallback: string}) {
  const [draft, setDraft] = useState(brand);
  const [failed, setFailed] = useState("");
  const [logo, setLogo] = useState(() => safeLogo(brand.logo_url));
  useEffect(() => {
    const timer = setTimeout(() => {
      setFailed("");
      setLogo(safeLogo(draft.logo_url));
    }, 500);
    return () => clearTimeout(timer);
  }, [draft.logo_url]);
  const [r,g,b] = [1,3,5].map(index => {
    const c = parseInt(draft.brand_color.slice(index, index + 2), 16) / 255;
    return c <= .04045 ? c / 12.92 : ((c + .055) / 1.055) ** 2.4;
  });
  const ink = .2126*r + .7152*g + .0722*b > .179 ? "#000" : "#fff";
  return (
    <Panel title="Checkout appearance">
      <div className="brand-editor">
      <div onChange={event => {
        const {name, type, checked, value} = event.target as HTMLInputElement;
        setDraft(previous => ({...previous, [name]: type === "checkbox" ? checked : value}));
      }}>
        <Form action="Save appearance" submit={async values => {
          const data = Object.fromEntries(Array.from(values.entries(), ([k,v]) => [k,String(v).trim()]));
          await api("/checkout_branding", {method:"PUT", data:{...data, auto_return:values.has("auto_return")}});
          updated("Checkout appearance saved.");
        }}>
          <TextField label="Public merchant name" name="display_name" value={brand.display_name} />
          <TextField label="Logo URL (HTTPS)" name="logo_url" type="url" value={brand.logo_url} />
          {failed && <p role="status">{t("The logo could not be loaded. Check the image URL.")}</p>}
          <TextField label="Button color" name="brand_color" type="color" value={brand.brand_color} />
          <label className="check"><input type="checkbox" role="switch" name="auto_return" defaultChecked={brand.auto_return} /> {t("Return buyers to your site 5 seconds after successful payment")}</label>
          <label>{t("Payment reminder")}<textarea name="reminder" rows={3} maxLength={240} defaultValue={brand.reminder} /></label>
          <TextField label="Support URL" name="support_url" type="url" value={brand.support_url} />
          <TextField label="Terms URL" name="terms_url" type="url" value={brand.terms_url} />
          <TextField label="Privacy policy URL" name="privacy_url" type="url" value={brand.privacy_url} />
          <p>{t("Use HTTPS for links. Buyers see your reminder in the language you enter. Leave optional fields blank to hide them.")}</p>
        </Form>
      </div>
      <aside className="checkout-sample">
        <div className="sample-total">
          <strong>{logo && failed !== logo && <img src={logo} alt="" referrerPolicy="no-referrer" onError={() => setFailed(logo)} />}
            {draft.display_name.trim() || fallback}</strong>
          <b>$129.00 USD</b>
          <small>{t("Checkout preview · Sample order")}</small>
        </div>
        <div className="sample-body">
          <strong>{t("Choose a payment method")}</strong>
          <p>{t("Network")} <b>TRON (TRC20)</b></p>
          <p>{t("Token")} <b>USDT</b></p>
          <div className="sample-action" style={{backgroundColor: draft.brand_color, color: ink}}>{t("Confirm and continue")}</div>
          {draft.reminder.trim() && <blockquote>{draft.reminder}</blockquote>}
          <div className="sample-links">
            {draft.support_url && <span>{t("Contact merchant")}</span>}
            {draft.terms_url && <span>{t("Terms")}</span>}
            {draft.privacy_url && <span>{t("Privacy")}</span>}
          </div>
          <small>{draft.auto_return ? t("Automatic return after 5 seconds") : t("Manual return after payment")}</small>
        </div>
      </aside>
      </div>
    </Panel>
  );
}

function safeLogo(input: string) {
  try {
    const url = new URL(input);
    return url.protocol === "https:" && !url.username && !url.password ? url.href : "";
  } catch { return ""; }
}
