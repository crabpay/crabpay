import {quoteState, visibleQuotes, type Rates} from "../rates";
import {locale, t} from "../i18n";
import { Setup, type SetupStatus } from "./Setup";
import { useCallback, useMemo, useState } from "react";
import { formatTime, networks, tokenAmount, type Health, type Inventory, type Page } from "../api";
import { Refresh, Details, Panel, Pill, ResourceMessage, Table, useResource, type PageProps } from "../components";
import { lowStock } from "./Addresses";
import { OrderTable, type Order } from "./Orders";
import { CheckoutDetails, CreateCheckout, PaymentDetails } from "./Payments";

import {changePercent, previousPeriod, receiptSeries, type Receipt, type Scope} from "../receipts";

interface Trend {
  setup: SetupStatus;
  today: string;
  from: string;
  to: string;
  orders: {total: number; paid: number; pending: number; expired: number; average_seconds: number | null};
  needs_review: number;
  data: Receipt[];
}

const orderIndex = "/dashboard/orders";
const dateLabel = (day: string) => new Date(day).toLocaleDateString(locale, {
  timeZone: "UTC", month: "short", day: "numeric",
});

function Volume({trend, prior, demo}: {trend: Trend; prior?: Trend; demo: boolean}) {
  const [scope, setScope] = useState<Scope>("mainnets");
  const [selected, setSelected] = useState("");
  const [day, setDay] = useState("");
  const days = 1 + (Date.parse(trend.to) - Date.parse(trend.from)) / 86400000;
  const previous = previousPeriod(trend.from, trend.to);
  const comparison = useMemo(() => receiptSeries(prior?.data ?? [], previous.to, days, scope),
    [prior,previous.to,days,scope]);
  const series = useMemo(() => receiptSeries(trend.data, trend.to, days, scope), [trend.data,trend.to,days,scope]);
  const single = series.find(group => group.asset === selected);
  const visible = single ? [single] : series;
  const dates = series[0]?.rows ?? [];
  const index = Math.max(0, dates.findIndex(row => row.day === (day || trend.to)));
  const peak = visible.reduce((max, group) =>
    group.rows.reduce((high,row) => row.amount > high ? row.amount : high, max), 1n);
  const format = (amount: bigint, asset: string) => tokenAmount(amount.toString()) + " " + asset;
  const paymentCount = (count: number) => count + " " + t(count === 1 ? "payment" : "payments");
  const choose = (asset: string) => setSelected(single?.asset === asset ? "" : asset);
  const values = (i: number) => visible.map(group => {
    const row = group.rows[i];
    return format(row.amount, group.asset) + " · " + paymentCount(row.count);
  }).join("  /  ");
  return <Panel title="Receipts" actions={
    <select aria-label={t("Network")} value={scope} onChange={e => {
      setScope(e.target.value as Scope);
      setSelected("");
      setDay("");
    }}>
      <option value="mainnets">{t("All mainnets")}</option>
      {Object.entries(networks).filter(([key]) => !demo || key !== "tron-nile").map(([key,name]) =>
        <option key={key} value={key}>{name}{key === "tron-nile" && " · " + t("Testnet")}</option>)}
    </select>
  }>
    {!series.length ? <p className="empty">{t("No receipts on these networks.")}</p> : <>
      <div className="receipt-assets" role="group" aria-label={t("Asset")}>
        {series.map(group => {
          const before = comparison.find(item => item.asset === group.asset)?.total ?? 0n;
          const change = changePercent(group.total, before);
          return <button key={group.asset} data-token={group.asset} aria-pressed={single === group}
            onClick={() => choose(group.asset)} disabled={series.length === 1 || days === 1}>
            <span className="asset-key">{group.asset}</span>
            <b>{tokenAmount(group.total.toString())}</b>
            <span className="asset-caption">
              {paymentCount(group.count)}
              {change && <small title={previous.from + " – " + previous.to + " · " + format(before, group.asset)}>
                {change} {t("vs previous period")}
              </small>}
            </span>
            {days > 1 && trend.to === trend.today &&
              <small>{t("Today")} · {tokenAmount(group.rows[days - 1].amount.toString())}</small>}
          </button>;
        })}
      </div>
      {days > 1 && <div className="volume-chart">
        <div className="trend-head">
          <strong>{t("Receipt trend")}</strong>
          {single && <button className="link" onClick={() => setSelected("")}>{t("Show all assets")}</button>}
        </div>
        <div className="day-detail" aria-live="polite">
          {dateLabel(dates[index].day)} · {values(index)}
        </div>
        <div className="chart-scroll">
          <div className="chart-track">
            <div className="trend-plot" role="group" aria-label={t("Daily receipts in UTC")}>
              <svg viewBox={`0 0 ${days} 1100`} preserveAspectRatio="none" aria-hidden="true">
                {visible.map(group => <polyline key={group.asset} data-token={group.asset}
                  fill="none" strokeWidth="2" vectorEffect="non-scaling-stroke" strokeLinejoin="round" strokeLinecap="round"
                  points={group.rows.map((row,i) => (i + .5) + "," + (1050 - Number(row.amount * 1000n / peak))).join(" ")} />)}
              </svg>
              {dates.map((row,i) => {
                const inspect = () => setDay(row.day);
                return <button key={row.day} onClick={inspect} onFocus={inspect} onPointerEnter={inspect}
                  aria-pressed={i === index} aria-label={row.day + " · " + values(i)}/>;
              })}
            </div>
            <div className="chart-scale">{Array.from(new Set([0,Math.floor(days/2),days-1])).map(i =>
              <span key={i}>{dateLabel(dates[i].day)}</span>)}</div>
          </div>
        </div>
      </div>}
      <details className="daily">
        <summary>{t("Network breakdown")}</summary>
        <Table headers={["Network","Asset","Received","Payments"]} empty="No receipts"
          rows={visible.flatMap(group => group.split.map(row => ({
            key: row.network + "/" + group.asset,
            cells: [networks[row.network],row.network === "base" && group.asset === "USDT" ? "Bridged USDT" : group.asset,
              format(row.amount,group.asset),row.count],
          })))}/>
      </details>
      {days > 1 && <details className="daily">
        <summary>{t("Daily breakdown")}</summary>
        <Table headers={["Date (UTC)", ...visible.map(group => group.asset)]} empty="No receipts"
          rows={dates.map((row,i) => ({key:row.day, cells:[row.day,...visible.map(group =>
            <span>{format(group.rows[i].amount,group.asset)} · {paymentCount(group.rows[i].count)}</span>)]})).reverse()}/>
      </details>}
    </>}
  </Panel>;
}

function Receiving({health, inventory}: {health: Health[]; inventory: Inventory[]}) {
  return <Panel title="Payment availability" actions={<a href="/dashboard/addresses">{t("Manage addresses →")}</a>}>
    <div className="networks">
      {health.map(chain => {
        const counts = inventory.find(row => row.network === chain.network);
        const empty = !counts?.available;
        const low = (counts?.available ?? 0) <= lowStock;
        const state = chain.stalled ? t("Scan stalled") : !chain.configured ? t("Disabled") :
          empty ? t("No addresses") : low ? t("Low stock") : chain.simulated ? t("Simulation active") : !chain.ready ? t("Initializing") : t("Ready");
        return <article className="network" key={chain.network}>
          <div className="network-heading">
            <strong>{networks[chain.network]}</strong>
            <Pill kind={chain.ready && !low ? "good" : chain.configured ? "warn" : ""}>{state}</Pill>
          </div>
          {chain.stalled && <small>{t("No scan progress for over 5 minutes. Check the worker and RPC node.")}</small>}
          <div>{counts?.available ?? 0} {t("available ·")} {counts?.reserved ?? 0} {t("reserved")}</div>
          <details>
            <summary>{t("Network details")}</summary>
            <Details className="" rows={[
              ["Finalized height", chain.latest_verified_height], ["Last scan progress", formatTime(chain.last_progress_at)],
              ["Default parity rate", chain.configured ? (chain.rate_available ? t("Available") : t("None")) : "—"],
              ["Used addresses", counts?.used ?? 0], ["Disabled addresses", counts?.disabled ?? 0],
            ]} />
          </details>
        </article>;
      })}
    </div>
  </Panel>;
}

function duration(seconds: number | null) {
  if (seconds == null) return "—";
  const unit = seconds < 60 ? "second" : seconds < 3600 ? "minute" : "hour";
  return new Intl.NumberFormat(locale, {style:"unit", unit, unitDisplay:"short", maximumFractionDigits:1})
    .format(seconds / (unit === "hour" ? 3600 : unit === "minute" ? 60 : 1));
}

function performanceChange(now: Trend["orders"], past?: Trend["orders"]) {
  if (!past?.total || !now.total) return null;
  const points = 100 * (now.paid / now.total - past.paid / past.total);
  const value = points.toLocaleString(locale, {maximumFractionDigits:1, signDisplay:"exceptZero"});
  return <small>{t("{value} pp vs previous period", {value})}</small>;
}

export function Overview(props: PageProps) {
  const {api, refresh, updated} = props;
  const [current, setCurrent] = useState<string>();
  const close = () => setCurrent(undefined);
  const [range, setRange] = useState("7");
  const [period, setPeriod] = useState("range=7");
  const load = useCallback(() => api<Trend>("/receipt_trend?" + period), [api,period]);
  const loadOrders = useCallback(() => api<Page<Order>>("/orders?limit=5"), [api]);
  const recent = useResource(loadOrders, refresh, 15000);
  const loadHealth = useCallback(() => Promise.all([
    api<{data: Health[]}>("/network_health"), api<{data: Inventory[]}>("/address_inventory"),
  ]), [api]);
  const {data, error} = useResource(load, refresh, 15000);
  const health = useResource(loadHealth, refresh, 30000);
  const previous = data && previousPeriod(data.from, data.to);
  const previousPath = previous && "/receipt_trend?from=" + previous.from + "&to=" + previous.to;
  const prior = useResource(useCallback(() => previousPath ? api<Trend>(previousPath) : Promise.resolve(undefined), [api,previousPath]), refresh);
  const rates = useResource(useCallback(() => api<Rates>("/quote_rates"), [api]), refresh, 30000);
  const chains = health.data?.[0].data.filter(chain => chain.configured) ?? [];
  const low = chains.filter(chain => (health.data?.[1].data.find(item => item.network === chain.network)?.available ?? 0) <= lowStock);
  const quotes = rates.data;
  const missing = quotes ? [...new Set(visibleQuotes(quotes, props.demo)
    .filter(row => chains.some(chain => chain.network === row.network) && row.mode === "automatic" &&
      quoteState(row.as_of, quotes.checked_at) !== "Ready")
    .map(row => row.currency.toUpperCase() + " / " + row.asset))] : [];
  return <>
    <header className="page-header overview-header">
      <h1>{t("Overview")}</h1>
      <div className="toolbar">
        <Refresh onClick={() => updated()} />
        <button className="primary" onClick={() => setCurrent("new")}>{t("+ Create payment link")}</button>
      </div>
    </header>
    {health.data && data?.setup && <Setup {...props} status={data.setup} health={health.data[0].data}
      inventory={health.data[1].data} open={setCurrent} />}
    {((data?.needs_review ?? 0) > 0 || low.length > 0 || missing.length > 0) &&
      <section className="attention-list">
        <h2>{t("Needs attention")}</h2>
        {data && data.needs_review > 0 && <a href={orderIndex + "?status=REVIEW_REQUIRED"}>
          <strong>{t("Needs review ·")} {data.needs_review}</strong><span>{t("View orders →")}</span>
        </a>}
        {!!low.length && <a href="/dashboard/addresses">
          <strong>{t("Low stock")} · {low.map(chain => networks[chain.network]).join(", ")}</strong><span>{t("Manage addresses →")}</span>
        </a>}
        {!!missing.length && <a href="/dashboard/settings?section=rates">
          <strong>{t("Rate unavailable")} · {missing.slice(0,3).join(", ")}{missing.length > 3 && " +" + (missing.length - 3)}</strong>
          <span>{t("Exchange rates")} →</span>
        </a>}
      </section>}
    <div className="toolbar report-range">
      <select aria-label={t("Date range")} value={range} onChange={e => {
        const next = e.target.value;
        setRange(next);
        if (next !== "custom") setPeriod("range=" + next);
      }}>
        {Object.entries({today:"Today",yesterday:"Yesterday","7":"Last 7 days","30":"Last 30 days",month:"This month",custom:"Custom dates"})
          .map(([key,label]) => <option key={key} value={key}>{t(label)}</option>)}
      </select>
      {range === "custom" && <form className="toolbar" onSubmit={e => {
        e.preventDefault();
        const form = new FormData(e.currentTarget);
        setPeriod("from=" + form.get("from") + "&to=" + form.get("to"));
      }}>
        <label>{t("From (UTC)")}<input type="date" required name="from" defaultValue={data?.from}/></label>
        <label>{t("To (UTC)")}<input type="date" required name="to" defaultValue={data?.to}/></label>
        <button>{t("Apply filters")}</button>
      </form>}
      {data && <small>{data.from} – {data.to} UTC</small>}
    </div>
    {(!data || error) ? <ResourceMessage error={error}/> : <>
      {data.data.length ? <Volume key={period} trend={data} prior={prior.data} demo={props.demo} /> :
        <Panel title="Receipts"><p className="empty">{t("No receipts in this period.")}</p>
          <button onClick={() => setCurrent("new")}>{t("Create payment link")}</button></Panel>}
      <h2>{t("Order summary")}</h2>
      <dl className="order-metrics">
        <div><dt>{t("Orders")}</dt><dd>{data.orders.total}</dd></div>
        <div><dt>{t("Success rate")}</dt><dd>{data.orders.total ? (data.orders.paid/data.orders.total).toLocaleString(locale,{style:"percent",maximumFractionDigits:1}) : "—"}</dd>{performanceChange(data.orders, prior.data?.orders)}</div>
        <div><dt>{t("Average time to payment")}</dt><dd>{duration(data.orders.average_seconds)}</dd></div>
        <div><dt>{t("Paid")}</dt><dd>{data.orders.paid}</dd></div>
        <div><dt>{t("In progress")}</dt><dd>{data.orders.pending}</dd></div>
        <div><dt>{t("Expired")}</dt><dd>{data.orders.expired}</dd></div>
      </dl>
      <p className="hint">{t("Orders use creation time. Receipts use payment success time.")}</p>
    </>}
    <Panel title="Recent orders" actions={<a href={orderIndex}>{t("View all orders →")}</a>}>
      {!recent.data || recent.error ? <ResourceMessage error={recent.error}/> : recent.data.data.length ?
        <OrderTable compact orders={recent.data.data} open={setCurrent} /> :
        <p className="empty">{t("Your orders will appear here.")}</p>}
    </Panel>
    {!health.data || health.error ? <ResourceMessage error={health.error} /> :
      <Receiving health={health.data[0].data.filter(chain => !props.demo || chain.simulated)} inventory={health.data[1].data} />}
    {current === "new" ? <CreateCheckout {...props} close={close} created={setCurrent} /> :
      current?.startsWith("csess_") ? <CheckoutDetails {...props} id={current} close={close} openPayment={setCurrent} /> :
        current && <PaymentDetails {...props} id={current} close={close} />}
  </>;
}
