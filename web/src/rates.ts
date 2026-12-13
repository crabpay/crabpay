const max = 9223372036854775807n;

// Merchants enter currency per token. The API stores the reciprocal.
export function fixedRate(input: string) {
  const text = input.trim();
  if (!/^\d{1,19}(?:\.\d{1,18})?$/.test(text)) return null;
  const [whole, fraction = ""] = text.split(".");
  const den = BigInt(whole + fraction);
  if (!den) return null;
  const num = 10n ** BigInt(fraction.length);
  let a = num, b = den;
  while (b) [a,b] = [b, a % b];
  if (num / a > max || den / a > max) return null;
  return {rate_num: String(num / a), rate_den: String(den / a)};
}

export function decimalPrice(num: string, den: string) {
  const divisor = BigInt(num);
  const scaled = BigInt(den) * 10n ** 18n;
  const digits = ((scaled + divisor / 2n) / divisor).toString().padStart(19, "0");
  return {text: digits.slice(0,-18) + ("." + digits.slice(-18)).replace(/0+$/, "").replace(/\.$/, ""),
    exact: scaled % divisor === 0n};
}

export function quoteState(asOf: string | null, checked: string) {
  if (!asOf) return "No quote";
  const age = Date.parse(checked) - Date.parse(asOf);
  return age >= 0 && age <= 600000 ? "Ready" : "Expired";
}

export interface QuoteSetting {
  enabled: boolean;
  currency: string;
  network: import("./api").Network;
  asset: string;
  mode: string;
  rate_num: string | null;
  rate_den: string | null;
  refresh_status: string | null;
  market_num: string | null;
  market_den: string | null;
  as_of: string | null;
}

export interface Rates {
  data: QuoteSetting[];
  receiving: Record<string, boolean>;
  checked_at: string;
}

const allPairs: [string, string][] = [
  ["tron-mainnet/USDT", "TRON · USDT"], ["tron-mainnet/TRX", "TRON · TRX"],
  ["tron-nile/USDT", "TRON Nile · USDT"], ["tron-nile/TRX", "TRON Nile · TRX"],
  ["base/USDC", "Base · USDC"], ["base/USDT", "Base · Bridged USDT"],
];

export function paymentPairs(demo: boolean) {
  return demo ? allPairs.filter(([id]) => ["base/USDT","base/USDC","tron-mainnet/USDT"].includes(id)) : allPairs;
}

export function visibleQuotes(rates: Rates, demo: boolean) {
  const methods = new Set(paymentPairs(demo).map(([id]) => id));
  return rates.data.filter(row => {
    const pair = row.network + "/" + row.asset;
    return row.enabled && rates.receiving[pair] && methods.has(pair);
  });
}

export function currencyChoices(codes: string[], enabled: Set<string>, search: string, locale: string) {
  const names = new Intl.DisplayNames([locale], {type: "currency"});
  const query = search.trim().toLowerCase();
  return codes.filter(code => code !== "usdc")
    .sort((a,b) => Number(enabled.has(b)) - Number(enabled.has(a)) || a.localeCompare(b))
    .map(code => ({code, name: names.of(code.toUpperCase()) ?? code.toUpperCase()}))
    .filter(({code,name}) => (code + " " + name).toLowerCase().includes(query));
}

export function groupedQuotes(rates: Rates, demo: boolean) {
  const groups = new Map<string, {row: QuoteSetting; networks: QuoteSetting["network"][]}>();
  for (const row of visibleQuotes(rates, demo)) {
    const id = [row.currency, row.asset, row.mode, row.rate_num, row.rate_den].join("/");
    const group = groups.get(id) ?? {row, networks: []};
    group.networks.push(row.network);
    if ((row.as_of ?? "") > (group.row.as_of ?? "")) group.row = row;
    groups.set(id, group);
  }
  return groups;
}
