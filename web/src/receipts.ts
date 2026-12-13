import type {Network} from "./api";

export interface Receipt {
  day: string;
  network: Network;
  asset: string;
  count: number;
  amount_base_units: string;
}

export type Scope = "mainnets" | Network;
const mainnet: Record<Network, boolean> = {"tron-mainnet": true, base: true, "tron-nile": false};
const priority = ["USDT", "USDC", "TRX"];
const dayMs = 86400000;

export function previousPeriod(from: string, to: string) {
  const start = Date.parse(from);
  const date = (ms: number) => new Date(ms).toISOString().slice(0, 10);
  return {from: date(start - (Date.parse(to) - start + dayMs)), to: date(start - dayMs)};
}

// Rounded tenths of a percent. Keep large token amounts out of floating point.
export function changePercent(total: bigint, previous: bigint) {
  if (!previous) return null;
  const delta = total - previous;
  const magnitude = ((delta < 0n ? -delta : delta) * 1000n + previous / 2n) / previous;
  const sign = magnitude === 0n ? "" : delta < 0n ? "−" : "+";
  return sign + (magnitude / 10n) + "." + (magnitude % 10n) + "%";
}

type Bucket = {amount: bigint; count: number};
function add<K>(map: Map<K, Bucket>, key: K, amount: bigint, count: number) {
  const bucket = map.get(key) ?? {amount: 0n, count: 0};
  bucket.amount += amount;
  bucket.count += count;
  map.set(key, bucket);
}

// All supported pairs use six decimals. Base Bridged USDT shares the USDT
// reporting unit, but the network split keeps its origin visible.
export function receiptSeries(data: Receipt[], endDay: string, days: number, scope: Scope = "mainnets") {
  const groups = new Map<string, {daily: Map<string, Bucket>; split: Map<Network, Bucket>}>();
  const end = Date.parse(endDay);
  const dates = Array.from({length: days}, (_, i) =>
    new Date(end - (days - 1 - i) * dayMs).toISOString().slice(0, 10));
  for (const row of data) {
    if (scope === "mainnets" ? !mainnet[row.network] : row.network !== scope) continue;
    if (row.day < dates[0] || row.day > endDay) continue;
    const group = groups.get(row.asset) ?? {daily: new Map<string, Bucket>(), split: new Map<Network, Bucket>()};
    const amount = BigInt(row.amount_base_units);
    add(group.daily, row.day, amount, row.count);
    add(group.split, row.network, amount, row.count);
    groups.set(row.asset, group);
  }
  const rank = (asset: string) => priority.includes(asset) ? priority.indexOf(asset) : priority.length;
  return Array.from(groups, ([asset, {daily, split}]) => {
    const rows = dates.map(day => ({day, ...(daily.get(day) ?? {amount: 0n, count: 0})}));
    return {
      asset, rows,
      split: Array.from(split, ([network, bucket]) => ({network, ...bucket}))
        .sort((a,b) => a.network.localeCompare(b.network)),
      total: rows.reduce((sum, row) => sum + row.amount, 0n),
      count: rows.reduce((sum, row) => sum + row.count, 0),
    };
  }).sort((a,b) => rank(a.asset) - rank(b.asset) || a.asset.localeCompare(b.asset));
}
