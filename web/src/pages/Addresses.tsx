import {t} from "../i18n";
import { useCallback, useEffect, useState } from "react";
import { errorMessage, networks, type Page, type Address, type Health, type Inventory, type Network } from "../api";
import { Pager, Copy, Dialog, Form, Panel, Pill, ResourceMessage, Table, useIdempotency, useResource, type PageProps } from "../components";

export const lowStock = 10;
const states = ["available", "reserved", "used", "disabled"];

export function Addresses(props: PageProps) {
  const {api, refresh, demo} = props;
  const [updating, setUpdating] = useState("");
  const [actionError, setActionError] = useState("");
  const [importing, setImporting] = useState<Network>();
  const [network, setNetwork] = useState("");
  const [state, setState] = useState("");
  const [search, setSearch] = useState("");
  const [page, setPage] = useState(1);
  const [term, setTerm] = useState("");
  useEffect(() => {
    const timer = setTimeout(() => {setTerm(search.trim()); setPage(1);}, 250);
    return () => clearTimeout(timer);
  }, [search]);
  const load = useCallback(() => Promise.all([
    api<{data: Inventory[]}>("/address_inventory"), api<{data: Health[]}>("/network_health"),
  ]), [api]);
  const {data, error} = useResource(load, refresh);
  const fetchPage = useCallback(() => {
    const params = new URLSearchParams({page: String(page)});
    if (network) params.set("network",network);
    if (state) params.set("state",state);
    if (term) params.set("q",term);
    return api<Page<Address>>("/address_page?" + params);
  }, [api, page, network, state, term]);
  const list = useResource(fetchPage, refresh);
  useEffect(() => {
    if (list.data?.data.length === 0 && page > 1) setPage(page-1);
  }, [list.data,page]);
  if (!data || error) return <ResourceMessage error={error} />;
  const [inventory, health] = data;
  const configured = new Set(health.data.filter(row => row.configured && !row.simulated).map(row => row.network));
  async function change(row: Address) {
    setUpdating(row.address);
    setActionError("");
    const enabled = row.state === "disabled";
    try {
      await api("/addresses/state", {method: "PATCH", data: {network: row.network, address: row.address, enabled}});
      props.updated(enabled ? t("Address enabled.") : t("Address disabled."));
    } catch (error) { setActionError(errorMessage(error)); }
    finally { setUpdating(""); }
  }
  return <>
    <Panel title="Address inventory" actions={<button className="primary" onClick={() =>
      setImporting(demo ? "base" : (network as Network || configured.values().next().value || "tron-mainnet"))}>{t("Import addresses")}</button>}>
      <p className="hint">{t("Each payment reserves one address permanently. Low stock starts at {count} remaining.", {count: lowStock})}</p>
      <div className="networks">
        {inventory.data.map(row => {
          const low = configured.has(row.network) && row.available <= lowStock;
          return <article className="network stock" key={row.network}>
            <div className="network-heading">
              <strong>{networks[row.network]}</strong>
              {low && <Pill kind="warn">{row.available ? t("Low stock") : t("Out of addresses")}</Pill>}
            </div>
            <div><b>{row.available}</b> {t("available")}</div>
            <small>{row.reserved} {t("reserved ·")} {row.used} {t("used ·")} {row.disabled} {t("disabled")}</small>
            {low && <button className="subtle" onClick={() => setImporting(row.network)}>{t("Import for")} {networks[row.network]}</button>}
          </article>;
        })}
      </div>
    </Panel>
    <Panel title="Imported addresses">
      <div className="toolbar list-filters">
        <input type="search" maxLength={128} placeholder={t("Search addresses")} aria-label={t("Search addresses")} value={search} onChange={e => { setSearch(e.target.value); }} />
        <select aria-label={t("Network")} value={network} onChange={e => { setNetwork(e.target.value); setPage(1); }}>
          <option value="">{t("All networks")}</option>
          {Object.entries(networks).map(([id,label]) => <option key={id} value={id}>{label}</option>)}
        </select>
        <select aria-label={t("State")} value={state} onChange={e => { setState(e.target.value); setPage(1); }}>
          <option value="">{t("All states")}</option>
          {states.map(key => <option key={key} value={key}>{t(key)}</option>)}
        </select>
        {(network || state || search) && <button className="link" onClick={() => {
          setSearch(""); setTerm(""); setNetwork(""); setState(""); setPage(1);
        }}>{t("Clear filters")}</button>}
      </div>
      {actionError && <p className="error" role="alert">{actionError}</p>}
      {!list.data || list.error ? <ResourceMessage error={list.error}/> : <>
      <Table headers={["Network", "Public address", "State", "Action"]}
        empty={network || state || term ? t("No addresses match these filters.") : t("Import public receiving addresses to accept payments.")}
        rows={list.data.data.map(row => ({
          key: row.network + row.address,
          cells: [networks[row.network], <><code>{row.address}</code> <Copy value={row.address} /></>,
            <Pill kind={row.state === "available" ? "good" : ""}>{row.state}</Pill>,
            ["available", "disabled"].includes(row.state) ? <button disabled={!!updating} onClick={() => change(row)}>
              {row.state === "disabled" ? t("Enable") : t("Disable")}</button> : "—"],
        }))} />
      <Pager page={page} change={setPage} hasMore={list.data.has_more}/>
      </>}
    </Panel>
    {importing && <ImportAddresses {...props} initial={importing} close={() => setImporting(undefined)} />}
  </>;
}

export function ImportAddresses({api, demo, updated, close, initial}: PageProps & {close: () => void; initial: Network}) {
  const key = useIdempotency();
  const [network, setNetwork] = useState<Network>(initial);
  const [input, setInput] = useState(() => demo ? "0xdeaddec0" + crypto.randomUUID().replaceAll("-", "") : "");
  const addresses = input.split(/\r?\n/).map(value => value.trim()).filter(Boolean);
  const distinct = new Set(addresses.map(address => network === "base" ? address.toLowerCase() : address));
  const duplicates = addresses.length - distinct.size;
  return <Dialog title="Import receiving addresses" close={close}>
    <Form action="Import addresses" submit={async () => {
      if (!addresses.length || addresses.length > 100) throw new Error("Enter 1 to 100 public addresses.");
      if (duplicates) throw new Error("Remove duplicate addresses before importing.");
      const data = {network, addresses};
      const result = await api<{imported_count: number}>("/addresses/bulk_import", {method: "POST", data, key: key(data)});
      close();
      updated(t("Imported {count} addresses.", {count: result.imported_count}));
    }}>
      <label>{t("Network")}<select value={network} disabled={demo} onChange={e => setNetwork(e.target.value as Network)}>
        {Object.entries(networks).map(([id,label]) => <option key={id} value={id}>{label}</option>)}
      </select></label>
      <label>{t("Public addresses, one per line")}<textarea rows={7} spellCheck={false} value={input} required onChange={e => setInput(e.target.value)} /></label>
      <p role="status">{addresses.length} / 100 · {duplicates} {t("duplicates")}</p>
      <p className="small">{demo ? t("Use synthetic Base addresses starting with 0xdeaddec0.") : t("Use only public receiving addresses. Never paste a private key or recovery phrase.")}</p>
    </Form>
  </Dialog>;
}
