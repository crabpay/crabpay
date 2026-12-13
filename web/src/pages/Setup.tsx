import {t} from "../i18n";
import { useState } from "react";
import { networks, type Health, type Inventory } from "../api";
import { Dialog, Secret, type PageProps } from "../components";
import { ImportAddresses } from "./Addresses";
import { EndpointForm } from "./Webhooks";

export interface SetupStatus {
  has_receipts: boolean;
  last_checkout: string | null;
  has_webhook: boolean;
}

function preference(id: string) {
  return "crabpay.setup.hidden." + id;
}

export function restoreGuide(id: string) {
  try { localStorage.removeItem(preference(id)); } catch { /* Session only. */ }
  location.assign("/dashboard?setup=show");
}

export function Setup(props: PageProps & {
  status: SetupStatus; health: Health[]; inventory: Inventory[]; open: (id: string) => void;
}) {
  const {status, health, inventory, account, demo, open} = props;
  const id = account?.merchant.id ?? "";
  const [dismissed, setDismissed] = useState(() => {
    if (new URLSearchParams(location.search).get("setup") === "show") return false;
    try { return localStorage.getItem(preference(id)) === "1"; } catch { return false; }
  });
  const [modal, setModal] = useState<"addresses" | "endpoint" | {secret: string}>();
  const [expanded, setExpanded] = useState<number>();
  const close = () => setModal(undefined);
  const ready = health.filter(row => row.ready);
  const hasAddresses = ready.some(row => inventory.some(stock => stock.network === row.network && stock.available > 0));
  const steps = [
    {title: "Merchant account", done: true, body: null},
    {title: "Connect a network", done: ready.length > 0, body: <>
      <p>{t("Configure both the API and worker. Run one worker per database.")}</p>
      <p>TRON · <code>TRON_NETWORK, TRON_HTTP_URL, USDT_CONTRACT_ADDRESS</code></p>
      <p>Base · <code>BASE_RPC_URL</code></p>
      {health.map(row => <div key={row.network}>{networks[row.network]} · {row.stalled ? t("Scan stalled") : row.configured ? t("Initializing") : t("Not configured")}</div>)}
      <a href="/dashboard/settings?section=health">{t("Network health →")}</a>
    </>},
    {title: "Import receiving addresses", done: hasAddresses, body: <>
      <p>{t("Import public addresses for a ready network. Each payment uses one address permanently.")}</p>
      <button onClick={() => setModal("addresses")}>{t("Import addresses")}</button>
    </>},
    {title: "Create your first payment link", done: !!status.last_checkout, body: <>
      <p>{t("Create an order and share its checkout link with the buyer.")}</p>
      <button onClick={() => open("new")}>{t("Create payment link")}</button>
    </>},
    demo ? {title: "Simulate a payment", done: status.has_receipts, body: <>
      <p>{t("Open a demo checkout, lock a receiving option and queue a simulated transfer. Never send real funds.")}</p>
      <button onClick={() => open(status.last_checkout ?? "new")}>{status.last_checkout ? t("Open latest order") : t("Create payment link")}</button>
    </>} : {title: "Set up webhooks", done: status.has_webhook, body: <>
      <p>{t("Receive signed payment updates at your endpoint.")}</p>
      <button onClick={() => setModal("endpoint")}>{t("Add endpoint")}</button>
    </>},
  ];
  const required = demo ? steps : steps.slice(0, -1);
  const count = required.filter(step => step.done).length;
  const complete = count === required.length;
  const active = expanded === undefined || steps[expanded]?.done ? steps.findIndex(step => !step.done) : expanded;
  if (dismissed || (!modal && status.has_receipts && new URLSearchParams(location.search).get("setup") !== "show")) return null;
  return <>
    <section className="setup">
      <div className="section-head">
        <h2>{complete ? t("Setup complete") : demo ? t("Try a demo payment") : t("Get started with CrabPay")}</h2>
        <button className="link" onClick={() => {
          try { localStorage.setItem(preference(id), "1"); } catch { /* Session only. */ }
          history.replaceState(null, "", "/dashboard");
          setDismissed(true);
        }}>{complete ? t("Dismiss") : t("Skip setup")}</button>
      </div>
      <div className="setup-progress"><progress max={required.length} value={count} aria-label={t("Setup progress")} /> {count} / {required.length}</div>
      {steps.some(step => !step.done) && <details className="setup-list">
        <summary>{t(steps.find(step => !step.done)?.title ?? "Setup complete")}</summary>
        {steps.map((step,index) => {
          const optional = !demo && index === 4;
          if (complete && !optional) return null;
          return <div className="setup-step" key={index}>
            <button disabled={step.done} aria-expanded={index === active} onClick={() => setExpanded(index === active ? -1 : index)}>
              <span aria-hidden="true">{step.done ? "✓" : "○"}</span>{t(step.title)}
              {optional && <small>{t("Optional")}</small>}
              {!step.done && <span aria-hidden="true">{index === active ? "−" : "+"}</span>}
            </button>
            {index === active && <div className="setup-body">{step.body}</div>}
          </div>;
        })}
      </details>}
    </section>
    {modal === "addresses" && <ImportAddresses {...props} initial={demo ? "base" : ready[0]?.network ?? "tron-mainnet"} close={close} />}
    {modal === "endpoint" && <EndpointForm {...props} close={close} created={secret => setModal({secret})} />}
    {typeof modal === "object" && <Dialog title="Signing secret" close={close}><Secret value={modal.secret} /></Dialog>}
  </>;
}
