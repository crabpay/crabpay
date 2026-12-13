import {t} from "../i18n";
import { useCallback, useState } from "react";
import { formatTime, scopes, type Key, type Page } from "../api";
import { Checkboxes, Dialog, Form, Panel, Pill, ResourceMessage, Secret, Table, TextField, usePagination, useResource, type PageProps } from "../components";

type Modal = { kind: "create"; previous?: Key } | { kind: "secret"; raw: string; previous?: Key } | { kind: "revoke"; key: Key };

export function ApiKeys({api, refresh, updated}: PageProps) {
  const [modal, setModal] = useState<Modal>();
  const [filter, setFilter] = useState("");
  const paging = usePagination();
  const query = paging.query + (filter ? "&active=" + filter : "");
  const load = useCallback(() => api<Page<Key>>("/api_keys" + query), [api, query]);
  const {data, error} = useResource(load, refresh);
  const close = () => setModal(undefined);
  return <>
    <nav className="section-switch" aria-label={t("Filter API keys")}>
      {[["", "All keys"], ["true", "Active"], ["false", "Expired or revoked"]].map(([value,label]) =>
        <button key={value} aria-pressed={filter === value} onClick={() => { paging.reset(); setFilter(value); }}>{t(label)}</button>)}
    </nav>
    {(!data || error) && <ResourceMessage error={error} />}
    {data && <Panel title="Issued API keys" actions={<>
      {paging.controls(data)}<button className="primary" onClick={() => setModal({kind: "create"})}>{t("Create key")}</button>
    </>}>
      <Table headers={["Name and prefix", "Permissions", "Created", "Expires", "State", "Actions"]} empty="No keys in this view."
        rows={data.data.map(row => {
          const state = row.revoked_at ? "Revoked" : row.expires_at && row.expires_at <= Date.now() / 1000 ? "Expired" : "Active";
          return {key: row.id, cells: [
            <><strong>{row.name || t("Bootstrap key")}</strong><small className="cell-note">{row.prefix}…</small></>,
            <div className="scope-list">{row.scopes.map(scope => <code key={scope}>{scope}</code>)}</div>,
            formatTime(row.created_at), row.expires_at ? formatTime(row.expires_at) : t("Never"),
            <Pill kind={state === "Active" ? "good" : ""}>{state}</Pill>,
            row.revoked_at ? formatTime(row.revoked_at) : <div className="toolbar">
              {state === "Active" && <button className="subtle" onClick={() => setModal({kind: "create", previous: row})}>{t("Rotate")}</button>}
              <button className="subtle danger" onClick={() => setModal({kind: "revoke", key: row})}>{t("Revoke")}</button></div>,
          ]};
        })} />
      {filter && !data.data.length && <button onClick={() => {paging.reset(); setFilter("");}}>{t("All keys")}</button>}
    </Panel>}
    {modal?.kind === "create" && <Dialog title={modal.previous ? t("Create replacement key") : t("Create API key")} close={close}>
      {modal.previous && <p className="hint">{t("Switch to the new key before revoking {key}.", {key: modal.previous.prefix + "…"})}</p>}
      <Form action="Create key" submit={async values => {
        const expiry = String(values.get("expires_at"));
        const data = {
          name: String(values.get("name")), scopes: values.getAll("scopes").map(String),
          ...(expiry && {expires_at: Math.floor(new Date(expiry).getTime() / 1000)}),
        };
        if (!data.scopes.length) throw new Error("Select at least one permission.");
        const result = await api<{key: string}>("/api_keys", {method: "POST", data});
        paging.reset();
        setFilter("");
        setModal({kind: "secret", raw: result.key, previous: modal.previous});
        updated();
      }}>
        <TextField label="Key name" name="name" value={modal.previous?.name} required placeholder={t("Order integration")} />
        <Checkboxes legend="Permissions" name="scopes" options={scopes} selected={modal.previous?.scopes.includes("*") ? scopes : modal.previous?.scopes ?? scopes.slice(0, 2)} />
        <label>{t("Expires at · local time (optional)")}
          <input type="datetime-local" name="expires_at" step="1" defaultValue={localExpiry(modal.previous?.expires_at)} />
        </label>
        <p className="small">{t("Leave blank for no expiration. Select only the permissions this integration uses.")}</p>
      </Form>
    </Dialog>}
    {modal?.kind === "secret" && <Dialog title="API key" close={close}><Secret value={modal.raw} />
      {modal.previous && <p className="hint">{t("After testing the new key, revoke {key}.", {key: modal.previous.prefix + "…"})}</p>}
    </Dialog>}
    {modal?.kind === "revoke" && <Dialog title="Revoke API key" close={close}>
      <Form destructive action="Revoke key" submit={async () => {
        await api("/api_keys/" + encodeURIComponent(modal.key.id) + "/revoke", {method: "POST"});
        close();
        updated("API key revoked.");
      }}>
        <p>{t("Revoke {key}? Requests will fail immediately. This cannot be undone.", {key: (modal.key.name || t("Bootstrap key")) + " (" + modal.key.prefix + "…)"})}</p>
      </Form>
    </Dialog>}
  </>;
}

function localExpiry(seconds?: number | null) {
  if (!seconds) return "";
  const date = new Date(seconds * 1000);
  return new Date(date.getTime() - date.getTimezoneOffset() * 60000).toISOString().slice(0, 19);
}
