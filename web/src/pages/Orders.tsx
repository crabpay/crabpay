import {t} from "../i18n";
import { useCallback, useEffect, useSyncExternalStore } from "react";
import { formatTime, formatMinorUnits, networks, tokenAmount, type Network, type Page } from "../api";
import { Amount, Icon, Refresh, paymentLabels, ResourceMessage, SelectField, Status, Table, TextField, type PageProps, useResource } from "../components";
import { CheckoutDetails, CheckoutRecords, CreateCheckout, PaymentDetails, PaymentRecords } from "./Payments";

export interface Order {
  id: string;
  reference: string;
  status: string;
  network: Network | null;
  asset: string | null;
  currency: string | null;
  amount_total: number | null;
  minor_units: number | null;
  amount_base_units: string | null;
  created_at: string;
  received_base_units: string | null;
  received_at: string | null;
  tx_hash: string | null;
}

const statuses = ["OPEN", "PENDING", "CONFIRMING", "SUCCEEDED", "EXPIRED", "REVIEW_REQUIRED", "CLOSED"];
const options = (values: string[]): [string, string][] => [["", "All"], ...values.map((value): [string, string] => [value, paymentLabels[value] ?? value])];

const filterKeys = ["q", "network", "asset", "currency", "status", "from", "to"];
const tabs = [
  ["", "All orders", "All checkout and direct payment orders."],
  ["sessions", "Payment links", "Includes links where the buyer has not chosen a payment method yet."],
  ["records", "Payment records", "Payments with an assigned receiving address, including unpaid ones."],
];
const base = "/dashboard/orders";

function subscribe(update: () => void) {
  const events = ["popstate", "hashchange", "orderschange"];
  events.forEach(event => window.addEventListener(event, update));
  return () => events.forEach(event => window.removeEventListener(event, update));
}

function navigate(query: URLSearchParams, replace = false) {
  const url = base + (query.size ? "?" + query : "");
  if (replace) history.replaceState(null, "", url);
  else if (url !== location.pathname + location.search + location.hash) history.pushState(null, "", url);
  window.dispatchEvent(new Event("orderschange"));
}

export function Orders(props: PageProps) {
  const href = useSyncExternalStore(subscribe, () => location.href, () => location.href);
  const url = new URL(href);
  const query = url.searchParams;
  const legacy = url.hash === "#payments" || (!url.hash && url.pathname === "/dashboard/payments");
  const tab = legacy ? "sessions" : query.get("view") || "";
  const active = tabs.find(([key]) => key === tab) ?? tabs[0];
  // Old bookmarks can carry filters that the cursor-based views cannot apply.
  useEffect(() => {
    const params = new URL(href).searchParams;
    if (active[0] && [...filterKeys, "page"].some(key => params.has(key))) {
      for (const key of [...filterKeys, "page"]) params.delete(key);
      params.set("view", active[0]);
      navigate(params, true);
    }
  }, [href, active]);
  const selected = query.get("detail") ?? "";
  const current = /^(csess_|pay_)[a-zA-Z0-9_-]+$/.test(selected) ? selected : "";
  const creating = selected === "new";
  const filters = new URLSearchParams();
  for (const key of filterKeys) {
    const value = query.get(key);
    if (value) filters.set(key, value);
  }
  const page = Math.min(2000, Math.max(1, Math.trunc(Number(query.get("page"))) || 1));
  function open(id: string, replace = false) {
    const next = new URLSearchParams(query);
    if (legacy) next.set("view", "sessions");
    if (id) next.set("detail", id);
    else next.delete("detail");
    navigate(next, replace);
  }
  const close = () => open("", true);
  return <>
    <header className="page-header overview-header">
      <h1>{t("Orders")}</h1>
      <div className="toolbar">
        <Refresh onClick={() => props.updated()} />
        <button className="primary" onClick={() => open("new")}>{t("+ Create payment link")}</button>
      </div>
    </header>
    <nav className="order-tabs" aria-label={t("Order views")}>
      {tabs.map(([key, label]) => <a key={key} href={base + (key ? "?view=" + key : "")}
        aria-current={key === active[0] ? "page" : undefined}
        onClick={event => {
          if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
          event.preventDefault();
          if (key === active[0]) return;
          const next = new URLSearchParams();
          if (key) next.set("view", key);
          navigate(next);
        }}>{t(label)}</a>)}
    </nav>
    <p className="hint order-view-help">{t(active[2])}</p>
    {tab === "records" ? <PaymentRecords {...props} open={open} /> :
      tab === "sessions" ? <CheckoutRecords {...props} open={open} /> :
      <OrderList {...props} filters={filters} page={page} open={open} />}
    {creating ? <CreateCheckout {...props} close={close} created={id => open(id, true)} /> :
      current.startsWith("csess_") ? <CheckoutDetails {...props} id={current} close={close} openPayment={open} /> :
      current && <PaymentDetails {...props} id={current} close={close} />}
  </>;
}

function OrderList({api, refresh, filters, page, open, demo}: PageProps & {
  filters: URLSearchParams; page: number; open: (id: string) => void;
}) {
  const catalog = useResource(useCallback(() => api<{data: {currency: string}[]}>("/pricing_currencies"), [api]), 0);
  const codes = new Set(catalog.data?.data.map(row => row.currency));
  const currency = filters.get("currency") || "";
  if (currency) codes.add(currency);
  const query = filters.toString();
  const load = useCallback(() => api<Page<Order>>("/orders?page=" + page + (query ? "&" + query : "")), [api, query, page]);
  const {data, error} = useResource(load, refresh, 15000);
  const status = filters.get("status") || "";
  function setFilter(key: string, value: string) {
    const next = new URLSearchParams(filters);
    if (value) next.set(key, value);
    else next.delete(key);
    navigate(next);
  }
  return <>
    <div className="order-shortcuts">
      {["", "PENDING", "CONFIRMING", "SUCCEEDED", "REVIEW_REQUIRED", "EXPIRED"].map(value =>
        <button key={value} aria-pressed={status === value} onClick={() => setFilter("status", value)}>
          {t(paymentLabels[value] ?? "All statuses")}
        </button>)}
    </div>
    <form key={query} className="order-search" onSubmit={event => {
      event.preventDefault();
      const next = new URLSearchParams();
      for (const [key, raw] of new FormData(event.currentTarget)) {
        const value = String(raw).trim();
        if (value) next.set(key, value);
      }
      navigate(next);
    }}>
      <div className="toolbar">
        <input name="q" type="search" maxLength={128} defaultValue={filters.get("q") ?? ""}
          aria-label={t("Search orders")} placeholder={t("Order ID, reference, TxID or address")} />
        <button type="submit">{t("Search")}</button>
        {query && <button className="link" type="button" onClick={() => navigate(new URLSearchParams())}>{t("Clear filters")}</button>}
        <a className="button icon-action" title={t("Export CSV")} aria-label={t("Export CSV")} href={"/dashboard/v1/orders.csv?" + query}><Icon name="download"/></a>
      </div>
      <details open={["network", "asset", "currency", "from", "to"].some(key => filters.has(key)) || status === "OPEN" || status === "CLOSED"}>
        <summary>{t("More filters")}</summary>
        <div className="filter-fields">
          <SelectField label="Status" name="status" value={status} options={options(statuses)} />
          <SelectField label="Network" name="network" value={filters.get("network") ?? ""} options={[["", "All"], ...Object.entries(networks).filter(([key]) => !demo || key !== "tron-nile" || filters.get("network") === key)]} />
          <SelectField label="Order currency" name="currency" value={currency}
            options={[["", "All"], ...[...codes].sort().map((code): [string,string] => [code, code.toUpperCase()])]} />
          <SelectField label="Asset" name="asset" value={filters.get("asset") ?? ""} options={options(demo && filters.get("asset") !== "TRX" ? ["USDT", "USDC"] : ["USDT", "USDC", "TRX"])} />
          <TextField label="From (UTC)" name="from" type="date" value={filters.get("from") ?? ""} />
          <TextField label="To (UTC)" name="to" type="date" value={filters.get("to") ?? ""} />
        </div>
        <div className="toolbar">
          {[["Today", 0, 0], ["Yesterday", 1, 1], ["Last 7 days", 6, 0], ["Last 30 days", 29, 0]].map(([label, start, end]) =>
            <button key={label} type="button" className="subtle" onClick={event => {
              const form = event.currentTarget.form!;
              const now = Date.now();
              const day = (offset: number) => new Date(now - offset * 86400000).toISOString().slice(0, 10);
              (form.elements.namedItem("from") as HTMLInputElement).value = day(Number(start));
              (form.elements.namedItem("to") as HTMLInputElement).value = day(Number(end));
              form.requestSubmit();
            }}>{t(String(label))}</button>)}
          <button type="submit">{t("Apply filters")}</button>
        </div>
      </details>
    </form>
    {(!data || error) ? <ResourceMessage error={error} /> : <OrderTable orders={data.data} open={open} />}
    {!error && data && !data.data.length && (query || page > 1) &&
      <button onClick={() => navigate(new URLSearchParams())}>{t("All orders")}</button>}
    {(page > 1 || data?.has_more) && <div className="order-pagination toolbar">
      <button disabled={page === 1} onClick={() => setFilter("page", String(page - 1))}>{t("Previous")}</button>
      <span>{t("Page")} {page}</span>
      <button disabled={!data?.has_more || page >= 2000} onClick={() => setFilter("page", String(page + 1))}>{t("Next")}</button>
    </div>}
  </>;
}

export function OrderTable({orders, open, compact = false}: {
  orders: Order[]; open: (id: string) => void; compact?: boolean;
}) {
  const headers = compact ? ["Order number", "Order total", "Received", "Status", "Created"]
    : ["Order number", "Order total", "Amount due", "Received", "Network", "Status", "Created"];
  return <Table headers={headers} empty="No orders match the filters."
    rows={orders.map(row => {
      const total = row.amount_total !== null && row.currency && row.minor_units !== null
        ? <Amount amount={formatMinorUnits(row.amount_total, row.minor_units)} currency={row.currency} /> : null;
      const expected = row.amount_base_units && row.asset
        ? <Amount amount={tokenAmount(row.amount_base_units)} currency={row.asset}/> : "—";
      const received = row.received_base_units && row.asset
        ? <Amount amount={tokenAmount(row.received_base_units)} currency={row.asset}/> : "—";
      const orderTotal = total ?? expected;
      const number = row.reference || row.id;
      const link = <button className="link table-reference" title={number} aria-label={number} onClick={() => open(row.id)}>
        {number.length > 22 ? number.slice(0, 10) + "…" + number.slice(-8) : number}
      </button>;
      const status = <Status value={row.status} />;
      const created = formatTime(row.created_at);
      return {key: row.id, open: () => open(row.id), cells: compact
        ? [link, orderTotal, received, status, created]
        : [link, orderTotal, expected, received, row.network ? networks[row.network] : "—", status, created]};
    })} />;
}
