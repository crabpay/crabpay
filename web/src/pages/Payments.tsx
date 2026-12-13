import {quoteState, visibleQuotes, type Rates} from "../rates";
import {t} from "../i18n";
import { useCallback, useEffect, useState } from "react";
import { formatTime, formatMinorUnits, money, networks, tokenAmount, parseMinorUnits, type Network, type Checkout, type Page, type Payment, type PricingCurrency } from "../api";
import {
  Amount, CheckoutLink, Copy, Details, Dialog, Form, Panel, ResourceMessage, SelectField, Status, Table,
  TextField, useIdempotency, usePagination, useResource, type PageProps,
} from "../components";

const orders = "/checkout/sessions";

type RecordProps = PageProps & {open: (id: string) => void};

export function CheckoutRecords({api, refresh, open}: RecordProps) {
  const {query, controls} = usePagination();
  const load = useCallback(() => api<Page<Checkout>>(orders + query), [api, query]);
  const {data, error} = useResource(load, refresh, 15000);
  if (!data || error) return <ResourceMessage error={error} />;
  return <Panel title="Payment links" actions={controls(data)}>
    <Table headers={["Total", "Status", "Reference", "Expires"]} empty="No payment links yet."
      rows={data.data.map(row => ({key: row.id, open: () => open(row.id), cells: [
        <Amount amount={formatMinorUnits(row.amount_total, row.minor_units)} currency={row.currency} />,
        <Status value={row.settlement_status || row.status} />,
        <button className="link table-reference" onClick={() => open(row.id)}>{row.client_reference_id || row.id}</button>,
        formatTime(row.expires_at),
      ]}))} />
  </Panel>;
}

export function PaymentRecords({api, refresh, open}: RecordProps) {
  const {query, controls} = usePagination();
  const load = useCallback(() => api<Page<Payment>>("/payments" + query), [api, query]);
  const {data, error} = useResource(load, refresh, 15000);
  if (!data || error) return <ResourceMessage error={error} />;
  return <Panel title="Payment records" actions={controls(data)}>
    <Table headers={["Amount due", "Status", "Payment", "Network"]} empty="Payment records appear after an address is reserved."
      rows={data.data.map(row => ({key: row.id, open: () => open(row.id), cells: [
        <Amount amount={row.amount} currency={row.asset} />,
        <Status value={row.status} />,
        <button className="link table-reference" onClick={() => open(row.id)}>{row.id}</button>,
        networks[row.network],
      ]}))} />
  </Panel>;
}

interface Estimate {
  network: Network; asset: string; available: boolean; estimated_base_units?: string;
}

async function unavailableReason(api: PageProps["api"], demo: boolean, currency: string) {
  if (currency !== "usdc") {
    const rates = await api<Rates>("/quote_rates");
    const rows = visibleQuotes(rates, demo).filter(row => row.currency === currency);
    if (rows.length && rows.every(row => row.mode === "automatic" && quoteState(row.as_of, rates.checked_at) !== "Ready")) {
      return "No current quote for this currency. Check Settings → Exchange rates.";
    }
  }
  return "No payment method is available for this currency. Check payment methods, addresses and exchange rates in Settings.";
}

export function CreateCheckout({api, demo, updated, close, created}: PageProps & {close: () => void; created: (id: string) => void}) {
  const key = useIdempotency();
  const load = useCallback(async () => {
    const [catalog, rates] = await Promise.all([
      api<{data: PricingCurrency[]}>("/pricing_currencies"),
      api<{data: {currency: string; enabled: boolean}[]}>("/quote_rates"),
    ]);
    const enabled = new Set(rates.data.filter(row => row.enabled).map(row => row.currency));
    return {data: catalog.data.filter(row => row.currency === "usdc" || enabled.has(row.currency))};
  }, [api]);
  const {data: catalog, error} = useResource(load, 0);
  const currencies = catalog && [
    ...catalog.data.filter(row => row.currency === "usd"),
    ...catalog.data.filter(row => row.currency !== "usd" && row.currency !== "usdc"),
    ...catalog.data.filter(row => row.currency === "usdc"),
  ];
  const [code, setCode] = useState("");
  const [amount, setAmount] = useState(demo ? "10.00" : "");
  const currency = currencies?.find(row => row.currency === code) ?? currencies?.[0];
  let minor: number | undefined;
  let invalid = "";
  if (amount && currency) {
    try { minor = parseMinorUnits(amount, currency.minor_units); }
    catch (error) { invalid = error instanceof Error ? error.message : "Invalid amount"; }
  }
  const path = currency ? "/receiving_options?currency=" + currency.currency + (minor ? "&amount_minor=" + minor : "") : "";
  const [requested, request] = useState("");
  useEffect(() => {
    const timer = setTimeout(() => request(path), 250);
    return () => clearTimeout(timer);
  }, [path]);
  const selectedCode = currency?.currency;
  const loadEstimate = useCallback(async () => {
    if (!requested || !selectedCode || requested !== path) return;
    const methods = await api<Estimate[]>(requested);
    const choices = methods.filter(row => row.available);
    const reason = choices.length ? "" : await unavailableReason(api, demo, selectedCode);
    return {choices, reason};
  }, [api, demo, requested, selectedCode, path]);
  const preview = useResource(loadEstimate, 0, 15000);
  const choices = !preview.error ? preview.data?.choices : undefined;
  return <Dialog title="Create payment link" close={close}>
    {!currencies || error ? <ResourceMessage error={error} /> : <Form action="Create payment link" disabled={!choices?.length || !minor} submit={async values => {
      const reference = String(values.get("reference"));
      const cancel = String(values.get("cancel"));
      const currency = currencies.find(option => option.currency === values.get("currency"));
      if (!currency) throw new Error("Select an order currency.");
      const data = {
        mode: "payment", success_url: String(values.get("success")),
        line_items: [{quantity: 1, price_data: {
          currency: currency.currency,
          unit_amount: parseMinorUnits(String(values.get("amount")), currency.minor_units),
          product_data: {name: String(values.get("item"))},
        }}],
        ...(reference && {client_reference_id: reference}),
        ...(cancel && {cancel_url: cancel}),
      };
      const methods = await api<Estimate[]>(path);
      if (!methods.some(method => method.available)) {
        throw new Error(await unavailableReason(api, demo, currency.currency));
      }
      const row = await api<Checkout>(orders, {method: "POST", data, key: key(data)});
      created(row.id);
      updated();
    }}>
      <p className="required-tip">{t("Fields marked * are required.")}</p>
      <label>{t("Item name")} *<input name="item" defaultValue={demo ? t("Sample order") : ""} required /></label>
      <div className="quote-inputs">
        <label>{t("Order total")} *<input name="amount" inputMode="decimal" required value={amount} onChange={e => setAmount(e.target.value)} /></label>
        <label>{t("Order currency")} *<select required name="currency" value={currency?.currency} onChange={e => setCode(e.target.value)}>
          {currencies.map(option => <option key={option.currency} value={option.currency}>{option.currency.toUpperCase()}</option>)}
        </select></label>
      </div>
      {invalid && <small role="alert">{t(invalid)}</small>}
      <section className="quote-preview" aria-live="polite">
        <strong>{t(minor ? "Estimated receipts" : "Payment methods")}</strong>
        {!choices ? <small>{preview.error || t("Loading…")}</small> : choices.length ? <>
          {choices.map(row => <div key={row.network + row.asset}>
            <span>{networks[row.network]} · {row.network === "base" && row.asset === "USDT" ? "Bridged USDT" : row.asset}</span>
            {row.estimated_base_units && <b>≈ {tokenAmount(row.estimated_base_units)} {row.asset}</b>}
          </div>)}
          <small>{t("The rate locks when the buyer chooses a payment method.")}</small>
        </> : <>
          <small>{t(preview.data?.reason ?? "Rate unavailable")}</small>
          <div><a target="_blank" rel="noopener" href="/dashboard/settings?section=rates">{t("Exchange rates")} ↗</a>
          <a target="_blank" rel="noopener" href="/dashboard/settings?section=methods">{t("Payment availability")} ↗</a></div>
        </>}
      </section>
      <TextField label="Merchant order number" name="reference" />
      <label>{t("Redirect after payment")} *<input name="success" type="url" placeholder="https://" defaultValue={demo ? location.origin + "/dashboard/orders" : ""} required /></label>
      <details className="more-options" onInvalidCapture={event => { event.currentTarget.open = true; }}>
        <summary>{t("More options")}</summary>
        <TextField label="Redirect after cancellation" name="cancel" type="url" />
      </details>
    </Form>}
  </Dialog>;
}

export function CheckoutDetails({api, demo, refresh, updated, id, close, openPayment}: PageProps & {
  id: string; close: () => void; openPayment: (id: string) => void;
}) {
  const [simulationQueued, setSimulationQueued] = useState(false);
  const key = useIdempotency();
  const path = orders + "/" + encodeURIComponent(id);
  const load = useCallback(async () => {
    const order = await api<Checkout>(path);
    const choices: [string, string][] = [];
    if (demo && order.status === "open" && !order.quote) {
      const token = new URL(order.url, location.origin).pathname.split("/").at(-1);
      if (!token) throw new Error("This checkout is missing its public token.");
      const page = await api<{receiving_options: {network: keyof typeof networks; asset: string}[]}>(
        "/v1/payment_pages/" + encodeURIComponent(token), {publicRoute: true}
      );
      for (const {network, asset} of page.receiving_options) {
        choices.push([network + ":" + asset, asset + " · " + (networks[network] || network)]);
      }
    }
    return {...order, choices};
  }, [api, path, demo]);
  const {data, error} = useResource(load, refresh, 15000);
  return <Dialog drawer title="Order details" close={close}>
    {!data || error ? <ResourceMessage error={error} /> : <>
      <Details rows={[
        ["Order number", <code>{data.id}</code>], ["Reference", data.client_reference_id], ["Total", money(data.amount_total, data.currency, data.minor_units)],
        ["Status", <Status value={data.settlement_status || data.status} />],
        ["Expires", formatTime(data.expires_at)], ["Buyer page", <><CheckoutLink url={data.url} /> <Copy label="Copy link" value={data.url} /></>],
        ...(data.quote ? [
          ["Amount due", data.quote.amount + " " + data.quote.asset],
          ["Network", networks[data.quote.network]],
          ["Locked rate", data.quote.rate + " " + data.quote.asset + " / " + data.currency.toUpperCase()],
          ["Rate source", data.quote.rate_source + (data.quote.rate_as_of ? " · " + formatTime(data.quote.rate_as_of) : "")],
          ["Address", <code>{data.quote.address}</code>],
        ] as [string, string | React.ReactNode][] : []),
      ]} />
      <div className="toolbar">
        {data.payment_id && <button onClick={() => openPayment(data.payment_id!)}>{data.settlement_status === "REVIEW_REQUIRED" ? t("Review payment") : t("View payment")}</button>}
        <button onClick={() => updated()}>{t("Refresh status")}</button>
        {data.choices.length > 0 && <Form action="Lock demo receiving option" submit={async values => {
          const pair = String(values.get("pair"));
          const [network, asset] = pair.split(":");
          const token = new URL(data.url, location.origin).pathname.split("/").at(-1);
          if (!token) throw new Error("This checkout is missing its public token.");
          await api("/v1/payment_pages/" + encodeURIComponent(token) + "/select", {
            method: "POST", publicRoute: true, data: {network, asset}, key: pair,
          });
          updated();
        }}>
          <SelectField label="Receiving option" name="pair" options={data.choices} />
        </Form>}
      </div>
      {demo && data.quote && (data.settlement_status === "PENDING" || data.settlement_status === "EXPIRED") && (
        simulationQueued ? <p className="notice" role="status">{t("Simulation queued. Status updates automatically.")}</p>
        : <Form action="Queue simulation" submit={async values => {
          const payload = {outcome: String(values.get("outcome"))};
          await api("/demo/sessions/" + encodeURIComponent(id) + "/simulate", {
            method: "POST", data: payload, key: key(payload),
          });
          setSimulationQueued(true);
        }}>
          <SelectField label="Outcome" name="outcome" options={data.status === "expired" ? [["late", "Late transfer"]] :
            [["exact", "Exact payment"], ["underpaid", "Underpayment"], ["overpaid", "Overpayment"], ["late", "Late transfer"]]} />
        </Form>
      )}
    </>}
  </Dialog>;
}

interface Activity {
  created: number;
  session_id: string | null;
  tx_hash: string | null;
  received_base_units: string | null;
  block_time: number | null;
  reason: string | null;
  resolution: string | null;
  resolved_at: number | null;
  note: string | null;
  events: {id: string; type: string; created: number}[];
}

const explorers = {
  base: "https://basescan.org/tx/0x",
  "tron-mainnet": "https://tronscan.org/#/transaction/",
  "tron-nile": "https://nile.tronscan.org/#/transaction/",
};

export function PaymentDetails(props: PageProps & {id: string; close: () => void}) {
  const {api, demo, refresh, id, close} = props;
  const path = "/payments/" + encodeURIComponent(id);
  const load = useCallback(async () => {
    const [payment, activity] = await Promise.all([
      api<Payment>(path), api<Activity>("/payment_activity/" + encodeURIComponent(id)),
    ]);
    return {payment, activity};
  }, [api, path, id]);
  const {data, error} = useResource(load, refresh, 15000);
  const payment = data?.payment;
  const activity = data?.activity;
  return <Dialog drawer title="Payment details" close={close}>
    {!payment || !activity || error ? <ResourceMessage error={error} /> : <>
      <div className="toolbar"><Status value={payment.status} /><Copy value={payment.id} label="Copy payment ID" /></div>
      <Transfer payment={payment} activity={activity} demo={demo} />
      {payment.status === "REVIEW_REQUIRED" && <Review key={id} {...props} path={path} activity={activity} />}
      <Details rows={[
        ["Payment", <code>{payment.id}</code>],
        ["Created", formatTime(activity.created)], ["Expires", formatTime(payment.expires_at)],
        ["Receiving address", <><code>{payment.address}</code> <Copy value={payment.address} /></>],
        ...(demo ? [] : [["Buyer page", <CheckoutLink url={payment.checkout_url} />]] as [string, React.ReactNode][]),
      ]} />
      {activity.resolution && <><h3>{t("Review decision")}</h3><Details rows={[
        ["Decision", t(activity.resolution)], ["Recorded", formatTime(activity.resolved_at)], ["Note", activity.note],
      ]} /></>}
      <h3>{t("Order activity")}</h3>
      <ol className="activity">
        {activity.events.map(event => <li key={event.id}>
          <strong>{event.type}</strong>
          <small>{formatTime(event.created)}</small>
          <a href={"/dashboard/webhooks?event_id=" + encodeURIComponent(event.id)}>{t("View deliveries →")}</a>
        </li>)}
        <li>{t("Payment created")} <small>{formatTime(activity.created)}</small></li>
      </ol>
    </>}
  </Dialog>;
}

function Transfer({payment, activity, demo}: {payment: Payment; activity: Activity; demo: boolean}) {
  const received = activity.received_base_units;
  const delta = received === null ? null : BigInt(received) - BigInt(payment.amount_base_units);
  const amount = (units: string) => tokenAmount(units) + " " + payment.asset;
  const hash = activity.tx_hash;
  return <section className="transfer-summary">
    <h3>{delta === null ? t("Payment request") : delta < 0n ? t("Underpayment") : delta > 0n ? t("Overpayment") : t("Transfer")}</h3>
    {activity.reason && <p>{t(activity.reason)}</p>}
    <Details rows={[
      ["Expected", amount(payment.amount_base_units)],
      ["Received", received === null ? "—" : amount(received)],
      ["Difference", delta === null ? "—" : (delta < 0n ? "−" : delta > 0n ? "+" : "") + amount(String(delta < 0n ? -delta : delta))],
      ["Network", networks[payment.network]],
      ["Block time", formatTime(activity.block_time)],
    ]} />
    {hash && <div className="hash"><code>{hash}</code>
      <div className="toolbar"><Copy value={hash} label="Copy TxID" />
        {!demo && <a target="_blank" rel="noopener noreferrer" href={explorers[payment.network] + hash}>{t("View transaction ↗")}</a>}
      </div>
    </div>}
  </section>;
}

function Review({api, updated, path, activity}: PageProps & {path: string; activity: Activity}) {
  const [decision, setDecision] = useState<"approve" | "close">();
  const [note, setNote] = useState("");
  const [saved, setSaved] = useState(false);
  if (saved) return <p role="status">{t("Decision recorded.")}</p>;
  const approve = decision === "approve";
  return <section className="review-box">
    <h3>{t("Review payment")}</h3>
    {!decision ? <>
      <label>{t("Review note (optional)")}<textarea rows={2} maxLength={500} value={note} onChange={e => setNote(e.target.value)} /></label>
      <div className="toolbar">
        <button className="danger" onClick={() => setDecision("close")}>{t("Close payment")}</button>
        <button className="primary" onClick={() => setDecision("approve")}>{t("Approve payment")}</button>
      </div>
    </> : <Form destructive={!approve} action={approve ? t("Confirm approval") : t("Confirm closure")} submit={async () => {
      await api(path + "/resolve", {method: "POST", data: {action: decision, ...(note.trim() && {reason: note.trim()})}});
      setSaved(true);
      updated("Review decision recorded.");
    }}>
      <p>{approve ? t("Mark this payment as paid? This queues {events} and may trigger fulfillment.", {events: activity.session_id ? "payment.succeeded, checkout.session.completed" : "payment.succeeded"}) :
        t("Close this payment without marking it paid? This queues payment.closed and does not issue a refund.")} {t("This decision is final.")}</p>
      {note.trim() && <p>{note}</p>}
      <button type="button" onClick={() => setDecision(undefined)}>{t("Back to review")}</button>
    </Form>}
  </section>;
}
