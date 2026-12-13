import {t} from "../i18n";
import { useCallback, useState } from "react";
import { eventTypes, formatTime, type Delivery, type Endpoint, type Page } from "../api";
import {
  Pager, Checkboxes, Copy, Details, Dialog, Form, Panel, Pill, ResourceMessage, Secret, SelectField, Status, Table,
  TextField, useIdempotency, usePagination, useResource, type PageProps,
} from "../components";

type Modal = {kind: "new"} | {kind: "edit"; endpoint: Endpoint} | {kind: "delivery"; delivery: Delivery} | {kind: "secret"; raw: string};

export function Webhooks(props: PageProps) {
  const {api, refresh} = props;
  const [modal, setModal] = useState<Modal>();
  const [status, setStatus] = useState("");
  const [endpoint, setEndpoint] = useState("");
  const [eventId, setEventId] = useState(() => new URLSearchParams(location.search).get("event_id") ?? "");
  const [page,setPage] = useState(1);
  const [from,setFrom] = useState("");
  const [to,setTo] = useState("");
  const filters = new URLSearchParams();
  if (from) filters.set("from",from);
  if (to) filters.set("to",to);
  if (status) filters.set("status", status);
  if (endpoint) filters.set("endpoint_id", endpoint);
  if (eventId) filters.set("event_id", eventId);
  const deliveryQuery = filters.toString();
  const paging = usePagination();
  const query = paging.query;
  const load = useCallback(() => api<Page<Endpoint>>("/webhook-endpoints" + query), [api, query]);
  const {data, error} = useResource(load, refresh);
  const loadDeliveries = useCallback(() => api<Page<Delivery>>("/delivery_page?page=" + page + "&" + deliveryQuery), [api, deliveryQuery, page]);
  const deliveries = useResource(loadDeliveries, refresh);
  function filterEvent(value: string) {
    setPage(1);
    setEventId(value);
    const url = new URL(location.href);
    if (value) url.searchParams.set("event_id", value);
    else url.searchParams.delete("event_id");
    history.replaceState(null, "", url);
  }
  const close = () => setModal(undefined);
  return <>
    {(!data || error) && <ResourceMessage error={error} />}
    {data && <>
    <Panel title="Endpoints" actions={<>
      {paging.controls(data)}<button className="primary" onClick={() => setModal({kind: "new"})}>{t("Add endpoint")}</button>
    </>}>
      <Table headers={["URL", "Event types", "State", "Activity"]} empty="No endpoints configured."
        rows={data.data.map(row => ({key: row.id, cells: [
          <button className="link" onClick={() => setModal({kind: "edit", endpoint: row})}>{row.url}</button>,
          row.enabled_events.length ? <details><summary>{row.enabled_events.length} {t("events")}</summary>
            {row.enabled_events.map(event => <small key={event} className="cell-note">{event}</small>)}</details> : t("All events"),
          <Pill kind={row.enabled ? "good" : ""}>{row.enabled ? t("Enabled") : t("Disabled")}</Pill>,
          <button className="subtle" onClick={() => { setEndpoint(row.id); filterEvent(""); setStatus(""); }}>{t("Deliveries")}</button>,
        ]}))} />
    </Panel></>}
    <Panel title="Recent deliveries">

      <div className="toolbar list-filters">
        <select aria-label={t("Delivery status")} value={status} onChange={e => {setStatus(e.target.value); setPage(1);}}>
          <option value="">{t("All statuses")}</option><option value="pending">{t("Pending")}</option>
          <option value="failed">{t("Failed")}</option><option value="delivered">{t("Delivered")}</option>
        </select>
        <button aria-pressed={status === "failed"} onClick={() => {setStatus(status === "failed" ? "" : "failed"); setPage(1);}}>{t("Failed")}</button>
        <label>{t("From (UTC)")}<input type="date" max={to} value={from} onChange={e=>{setFrom(e.target.value); setPage(1);}}/></label>
        <label>{t("To (UTC)")}<input type="date" min={from} value={to} onChange={e=>{setTo(e.target.value); setPage(1);}}/></label>
        <form className="toolbar" key={eventId} onSubmit={e => {
          e.preventDefault();
          filterEvent(String(new FormData(e.currentTarget).get("event")).trim());
        }}>
          <input aria-label={t("Event ID")} placeholder={t("Event ID")} name="event" defaultValue={eventId} />
          <button>{t("Find event")}</button>
        </form>
        {endpoint && <span className="small">{t("Endpoint")} {endpoint}</span>}
        {deliveryQuery && <button className="link" onClick={() => { setFrom(""); setTo(""); setEndpoint(""); setStatus(""); filterEvent(""); }}>{t("Clear filters")}</button>}
      </div>
      {!deliveries.data || deliveries.error ? <ResourceMessage error={deliveries.error} /> :
      <Table headers={["Event", "Endpoint", "Status", "Attempts", "Last HTTP status", "Delivered or next retry"]} empty="No recent deliveries match this view."
        rows={deliveries.data.data.map(row => ({key: row.id, cells: [
          <button className="link" onClick={() => setModal({kind: "delivery", delivery: row})}>{row.event_type}</button>,
          <span title={row.endpoint_id}>{data?.data.find(item => item.id === row.endpoint_id)?.url ?? row.endpoint_id}</span>,
          <Status value={row.status} />, row.attempt_count, row.last_status_code, formatTime(row.delivered_at ?? row.next_attempt_at),
        ]}))} />}
      {!deliveryQuery && deliveries.data?.data.length === 0 && !data?.data.length &&
        <button onClick={() => setModal({kind:"new"})}>{t("Add endpoint")}</button>}
      {deliveries.data && <Pager page={page} change={setPage} hasMore={deliveries.data.has_more}/>}
    </Panel>
    {(modal?.kind === "new" || modal?.kind === "edit") && <EndpointForm {...props}
      endpoint={modal.kind === "edit" ? modal.endpoint : undefined} close={close}
      created={raw => { paging.reset(); setModal({kind: "secret", raw}); }} />}
    {modal?.kind === "delivery" && <DeliveryDialog {...props} id={modal.delivery.id} close={close} />}
    {modal?.kind === "secret" && <Dialog title="Signing secret" close={close}><Secret value={modal.raw} /></Dialog>}
  </>;
}

export function EndpointForm({api, updated, endpoint, created, close}: PageProps & {
  endpoint?: Endpoint; created: (raw: string) => void; close: () => void;
}) {
  return <Dialog title={endpoint ? t("Edit endpoint") : t("Add endpoint")} close={close}>
    <Form action={endpoint ? t("Save endpoint") : t("Add endpoint")} submit={async values => {
      const data = {
        url: String(values.get("url")), description: String(values.get("description")),
        enabled_events: values.getAll("events").map(String),
        ...(endpoint && {enabled: values.get("state") === "enabled"}),
      };
      if (endpoint) {
        await api("/webhook-endpoints/" + encodeURIComponent(endpoint.id), {method: "PATCH", data});
        close();
        updated("Endpoint updated.");
      } else {
        const result = await api<{signing_secret: string}>("/webhook-endpoints", {method: "POST", data});
        created(result.signing_secret);
        updated();
      }
    }}>
      <TextField label="Webhook URL" name="url" value={endpoint?.url} type="url" required />
      <TextField label="Description" name="description" value={endpoint?.description} />
      <Checkboxes legend="Events · leave all unchecked to receive every event" name="events"
        options={eventTypes} selected={endpoint?.enabled_events ?? []} />
      {endpoint && <SelectField label="Endpoint state" name="state"
        options={[["enabled", "Enabled"], ["disabled", "Disabled"]]} value={endpoint.enabled ? "enabled" : "disabled"} />}
    </Form>
  </Dialog>;
}

function DeliveryDialog({api, refresh, updated, id, close}: PageProps & {id: string; close: () => void}) {
  const [confirm, setConfirm] = useState(false);
  const path = "/webhook-deliveries/" + encodeURIComponent(id);
  const key = useIdempotency();
  const load = useCallback(() => api<Delivery>(path), [api, path]);
  const {data, error} = useResource(load, refresh);
  return <Dialog title="Delivery details" close={close}>
    {!data || error ? <ResourceMessage error={error} /> : <>
      <Details rows={[
        ["Delivery", <code>{data.id}</code>], ["Event ID", <><code>{data.event_id}</code> <Copy value={data.event_id} /></>], ["Event type", data.event_type],
        ["Endpoint", <code>{data.endpoint_id}</code>], ["Status", t(data.status)], ["Attempts", data.attempt_count],
        ["HTTP status", data.last_status_code], ["Last error", data.last_error],
        ["Delivered", formatTime(data.delivered_at)], ["Next attempt", formatTime(data.next_attempt_at)],
      ]} />
      {!confirm ? <button onClick={() => setConfirm(true)}>{t("Replay delivery")}</button> :
      <Form action="Confirm replay" submit={async () => {
        await api(path + "/replay", {method: "POST", key: key()});
        close();
        updated("Delivery queued with the original event ID.");
      }}>
        <p>{t("Send this event again with the same event ID? The receiver may have already processed it.")}</p>
        <button type="button" onClick={() => setConfirm(false)}>{t("Cancel")}</button>
      </Form>}
    </>}
  </Dialog>;
}
