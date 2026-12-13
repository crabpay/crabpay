import {t} from "./i18n";
import { useEffect, useId, useRef, useState, type FormEvent, type ReactNode } from "react";
import { errorMessage, type Page } from "./api";

const paths = {
  expand: "m7 9 5-5 5 5M7 15l5 5 5-5",
  globe: "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0M3 12h18M12 3q-8 9 0 18 8-9 0-18",
  next: "m9 6 6 6-6 6",
  check: "m5 12 4 4L19 6",
  logout: "M10 4H4v16h6m-1-8h12m-5-5 5 5-5 5",
  System: "M3 4h18v13H3zM12 17v3m-4 0h8",
  Light: "M16 12a4 4 0 1 1-8 0 4 4 0 0 1 8 0M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5",
  Dark: "M20.5 14A9 9 0 0 1 10 3.5 9 9 0 1 0 20.5 14Z",
  refresh: "M20 5v5h-5M4 19v-5h5M4 9a8.5 8.5 0 0 1 16 1M20 15a8.5 8.5 0 0 1-16-1",
  download: "M12 3v12m-5-5 5 5 5-5M4 16v4h16v-4",
  copy: "M9 9h11v12H9zM5 15H3V3h11v2",
};

export function Icon({name}: {name: keyof typeof paths}) {
  return <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor"
    strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d={paths[name]}/></svg>;
}

export function Refresh({onClick}: {onClick: () => void}) {
  return <button className="icon-action" title={t("Refresh")} aria-label={t("Refresh")} onClick={onClick}>
    <Icon name="refresh"/>
  </button>;
}

export function Wordmark() {
  return <div className="wordmark"><span className="mark" aria-hidden="true">C</span>CrabPay</div>;
}

export function Pill({children, kind = ""}: {children: ReactNode; kind?: string}) {
  return <span className={`pill ${kind}`}>{typeof children === "string" ? t(children) : children}</span>;
}

export const paymentLabels: Record<string, string> = {
  OPEN: "Awaiting payment method", PENDING: "Awaiting payment", CONFIRMING: "Confirming",
  SUCCEEDED: "Paid", REVIEW_REQUIRED: "Needs review", EXPIRED: "Expired", CLOSED: "Closed",
  open: "Awaiting payment method", complete: "Paid", expired: "Expired",
};

export function Status({value}: {value: string}) {
  const kind = ["SUCCEEDED", "paid", "complete", "delivered"].includes(value) ? "good"
    : value === "REVIEW_REQUIRED" ? "warn"
    : ["failed", "FAILED"].includes(value) ? "failed"
    : ["PENDING", "CONFIRMING", "pending"].includes(value) ? "progress" : "";
  return <Pill kind={kind}>{t(paymentLabels[value] ?? value.replaceAll("_", " "))}</Pill>;
}

export function Panel({title, actions, children}: {title: string; actions?: ReactNode; children: ReactNode}) {
  return <section className="panel">
    <header className="section-head"><h2>{t(title)}</h2>{actions && <div className="toolbar">{actions}</div>}</header>
    {children}
  </section>;
}

export function Amount({amount, currency}: {amount: string; currency: string}) {
  return <strong className="table-amount">{amount} <small>{currency.toUpperCase()}</small></strong>;
}

export function Table({headers, rows, empty}: {
  headers: string[]; rows: {key: string; cells: ReactNode[]; open?: () => void}[]; empty: string;
}) {
  return rows.length ? <div className="table-scroll" tabIndex={0}><table>
    <thead><tr>{headers.map(header => <th key={header} scope="col">{t(header)}</th>)}</tr></thead>
    <tbody>{rows.map(row => <tr key={row.key} className={row.open ? "interactive-row" : undefined}
      onClick={row.open && (event => {
        if (!(event.target as Element).closest("a, button, input, summary") && !window.getSelection()?.toString()) row.open?.();
      })}>{row.cells.map((cell, index) =>
      <td key={headers[index]} data-label={t(headers[index])}>{cell ?? "—"}</td>)}</tr>)}</tbody>
  </table></div> : <p className="empty">{t(empty)}</p>;
}

export function Details({rows, className = "detail-row"}: {
  rows: [string, ReactNode][]; className?: string;
}) {
  return <dl>{rows.map(([label, value]) => <div key={label} className={className}>
    <dt>{t(label)}</dt><dd>{value ?? "—"}</dd>
  </div>)}</dl>;
}

export function CheckoutLink({url}: {url: string}) {
  const destination = new URL(url, location.origin);
  return ["https:", "http:"].includes(destination.protocol) ?
    <a className="button" href={destination.href} target="_blank" rel="noopener noreferrer">{t("Open checkout ↗")}</a> : null;
}

export function Dialog({title, children, close, drawer}: {
  drawer?: boolean; title: string; children: ReactNode; close: () => void}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  useEffect(() => {
    const node = dialog.current;
    node?.showModal();
    return () => { if (node?.open) node.close(); };
  }, []);
  return <dialog className={drawer ? "drawer" : undefined} ref={dialog} aria-labelledby={titleId} onCancel={event => { event.preventDefault(); close(); }}>
    <div className="dialog-head">
      <h2 id={titleId}>{t(title)}</h2><button type="button" className="subtle" aria-label={t("Close dialog")} onClick={close}>{t("Close")}</button>
    </div>
    {children}
  </dialog>;
}

export function Form({action, children, submit, destructive, disabled}: {
  disabled?: boolean;
  destructive?: boolean;
  action: string; children?: ReactNode; submit: (values: FormData) => Promise<void>;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  async function onSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy || disabled) return;
    const data = new FormData(event.currentTarget);
    setError("");
    setBusy(true);
    try { await submit(data); }
    catch (error) { setError(errorMessage(error)); }
    finally { setBusy(false); }
  }
  return <form onSubmit={onSubmit}>
    {children}
    {error && <p className="error" role="alert">{t(error)}</p>}
    <button className={destructive ? "destructive" : "primary"} disabled={busy || disabled} type="submit">{busy ? t("Working…") : t(action)}</button>
  </form>;
}

export function Checkboxes({legend, name, options, selected}: {
  legend: string; name: string; options: string[]; selected: string[];
}) {
  return <fieldset><legend>{t(legend)}</legend>{options.map(value => <label className="check" key={value}>
    <input type="checkbox" name={name} value={value} defaultChecked={selected.includes(value)} />{value}
  </label>)}</fieldset>;
}

export function TextField({label, name, value = "", type = "text", required = false, placeholder}: {
  label: string; name: string; value?: string; type?: string; required?: boolean; placeholder?: string;
}) {
  return <label>{t(label)}<input name={name} type={type} defaultValue={value} required={required} placeholder={placeholder && t(placeholder)} /></label>;
}

export function SelectField({label, name, options, value}: {
  label: string; name: string; options: [string, string][]; value?: string;
}) {
  return <label>{t(label)}<select name={name} defaultValue={value}>
    {options.map(([key, text]) => <option key={key} value={key}>{t(text)}</option>)}
  </select></label>;
}

export function Copy({value, label = "Copy"}: {value: string; label?: string}) {
  const [message, setMessage] = useState("");
  useEffect(() => {
    if (!message) return;
    const timer = setTimeout(() => setMessage(""), 2200);
    return () => clearTimeout(timer);
  }, [message]);
  return <button type="button" className="icon-action copy" title={t(message || label)} aria-label={t(message || label)} aria-live="polite" onClick={async () => {
    try { await navigator.clipboard.writeText(value); setMessage("Copied"); }
    catch { setMessage("Select and copy manually"); }
  }}>{message && message !== "Copied" ? t(message) : <Icon name={message ? "check" : "copy"}/>}</button>;
}

export function Secret({value}: {value: string}) {
  const [status, setStatus] = useState("");
  return <div>
    <p>{t("Copy this secret now. It is shown once.")}</p><output>{value}</output>
    <button type="button" onClick={async () => {
      try { await navigator.clipboard.writeText(value); setStatus("Copied."); }
      catch { setStatus("Select and copy the secret manually."); }
    }}>{t("Copy secret")}</button> <span role="status">{t(status)}</span>
  </div>;
}

export function useIdempotency() {
  const previous = useRef<{body: string; key: string} | undefined>(undefined);
  return (data?: object) => {
    const body = JSON.stringify(data ?? null);
    if (previous.current?.body !== body) previous.current = {body, key: crypto.randomUUID()};
    return previous.current.key;
  };
}

export function useResource<T>(load: () => Promise<T>, refresh: number, interval = 0) {
  const [result, setResult] = useState<{load?: () => Promise<T>; data?: T; error?: string}>({});
  useEffect(() => {
    let active = true;
    let busy = false;
    let timer: ReturnType<typeof setTimeout>;
    async function run() {
      if (!active || busy) return;
      busy = true;
      clearTimeout(timer);
      try {
        const data = await load();
        if (active) setResult({load, data});
      } catch (error) {
        if (active) setResult(previous => ({
          load, data: previous.load === load ? previous.data : undefined, error: errorMessage(error),
        }));
      } finally {
        busy = false;
        if (active && interval && !document.hidden) timer = setTimeout(run, interval);
      }
    }
    function visibility() {
      if (document.hidden) clearTimeout(timer);
      else void run();
    }
    void run();
    if (interval) document.addEventListener("visibilitychange", visibility);
    return () => {
      active = false;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", visibility);
    };
  }, [load, refresh, interval]);
  return result.load === load ? result : {};
}

export function Pager({page, hasMore, change}: {page: number; hasMore: boolean; change: (page: number) => void}) {
  if (page === 1 && !hasMore) return null;
  return <div className="toolbar order-pagination">
    <button disabled={page === 1} onClick={() => change(page-1)}>{t("Previous")}</button>
    {t("Page")} {page}
    <button disabled={!hasMore} onClick={() => change(page+1)}>{t("Next")}</button>
  </div>;
}

export function ResourceMessage({error}: {error?: string}) {
  return error ? <p className="error" role="alert">{t(error)}</p> : <p className="empty" role="status">{t("Loading…")}</p>;
}

export function usePagination() {
  const [cursors, setCursors] = useState<string[]>([]);
  const cursor = cursors.at(-1);
  return {
    query: "?limit=20" + (cursor ? "&starting_after=" + encodeURIComponent(cursor) : ""),
    reset: () => setCursors([]),
    controls: (page: Page<{id: string}>) => {
      const last = page.data.at(-1);
      return <>
        {cursor && <button type="button" onClick={() => setCursors(cursors.slice(0, -1))}>{t("Previous")}</button>}
        {page.has_more && last && <button type="button" onClick={() => setCursors([...cursors, last.id])}>{t("Next")}</button>}
      </>;
    },
  };
}

export interface PageProps {
  account?: Pick<import("./api").Session, "merchant" | "user">;
  api: import("./api").Api;
  demo: boolean;
  refresh: number;
  updated: (notice?: string) => void;
}
