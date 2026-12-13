import {locale, t} from "./i18n";
export type Network = "tron-mainnet" | "tron-nile" | "base";

export const networks: Record<Network, string> = {
  "tron-mainnet": "TRON", "tron-nile": "TRON Nile", base: "Base",
};

export const scopes = ["payments:read", "payments:write", "webhooks:read", "webhooks:write"];
export const eventTypes = [
  "payment.confirming", "payment.expired", "payment.review_required", "payment.succeeded",
  "payment.closed", "checkout.session.completed", "checkout.session.expired",
];

export interface Session {
  merchant: { id: string; name: string };
  user: { id: string; email: string };
  csrf_token: string;
  demo: boolean;
}
export interface Page<T> { data: T[]; has_more: boolean }
export interface PricingCurrency { currency: string; minor_units: number }
export interface Inventory { network: Network; available: number; reserved: number; used: number; disabled: number }
export interface Health {
  network: Network;
  configured: boolean;
  ready: boolean;
  stalled: boolean;
  simulated: boolean;
  latest_verified_height: number | null;
  last_progress_at: number | null;
  rate_available: boolean;
}
export interface Address { network: Network; address: string; state: string }
export interface Payment extends Address {
  amount_base_units: string;
  id: string;
  status: string;
  asset: string;
  amount: string;
  expires_at: string;
  checkout_url: string;
}
export interface Checkout {
  id: string;
  url: string;
  client_reference_id: string | null;
  amount_total: number;
  currency: string;
  minor_units: number;
  status: string;
  settlement_status: string | null;
  expires_at: number;
  payment_id: string | null;
  quote: { amount: string; asset: string; network: Network; address: string; rate: string; rate_source: string; rate_as_of: number | null } | null;
}
export interface Key {
  created_at: number;
  id: string;
  name: string;
  prefix: string;
  scopes: string[];
  expires_at: number | null;
  revoked_at: number | null;
}
export interface Endpoint {
  id: string;
  url: string;
  description: string;
  enabled_events: string[];
  enabled: boolean;
}
export interface Delivery {
  id: string;
  event_id: string;
  endpoint_id: string;
  event_type: string;
  status: string;
  attempt_count: number;
  last_status_code: number | null;
  last_error: string | null;
  delivered_at: string | null;
  next_attempt_at: string | null;
}

interface Options {
  method?: "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
  data?: object;
  key?: string;
  publicRoute?: boolean;
}

const errors = new Map(Object.entries({
  unauthorized: "Check your email and password.", incorrect_password: "Current password is incorrect.",
  invalid_password: "Use 12 to 256 characters.", email_in_use: "Email already registered.",
  invalid_date: "Check the date range.", invalid_period: "Choose up to 366 days ending no later than today.",
  rate_limited: "Too many requests. Try again in a minute.", invalid_address: "Check the address and network.",
  address_exists: "Address already imported.", address_pool_empty: "Out of addresses",
  invalid_url: "Use HTTPS URLs without credentials.", invalid_branding: "Check the checkout name, reminder and color.",
  invalid_webhook_url: "Check the webhook URL.", invalid_scopes: "Select at least one permission.",
  invalid_expiry: "Select a future expiration time.", address_unavailable: "Only available or disabled addresses can be changed.",
  invalid_status: "Refresh and check the current status.",
  invalid_success_url: "Check the return URL.", invalid_cancel_url: "Check the return URL.",
  invalid_rate: "Check the exchange rate.", network_unavailable: "Network unavailable.",
  invalid_currency: "Select an order currency.", invalid_telegram_settings: "Check the bot token and chat ID.",
  invalid_email: "Check your email address.", invalid_name: "Enter a merchant name.",
  invalid_search: "Check your search.", unavailable: "Service unavailable. Try again later.",
}));

export class ApiError extends Error {
  constructor(message: string, public readonly status: number) {
    super(message);
  }
}

export type Api = <T = void>(path: string, options?: Options) => Promise<T>;

export function createApi(csrf?: string): Api {
  return async <T>(path: string, {method = "GET", data, key, publicRoute = false}: Options = {}) => {
    const headers = new Headers();
    if (data) headers.set("Content-Type", "application/json");
    if (csrf && method !== "GET" && !publicRoute) headers.set("X-CSRF-Token", csrf);
    if (key) headers.set("Idempotency-Key", key);
    const response = await fetch((publicRoute ? "" : "/dashboard/v1") + path, {
      method, headers, credentials: publicRoute ? "omit" : "same-origin", cache: "no-store",
      body: data ? JSON.stringify(data) : undefined,
    });
    if (response.status === 204) return undefined as T;
    const body = await response.json().catch(() => null);
    if (!response.ok) {
      const error = body?.error;
      const key = error?.code === "invalid_name" && path === "/api_keys" ? "Enter a key name." : errors.get(error?.code);
      const message = key ? t(key) : error?.message || t("The request could not be completed.");
      throw new ApiError(error?.param ? String(error.param) + " · " + message : message, response.status);
    }
    return body as T;
  };
}

export function errorMessage(error: unknown) {
  if (error instanceof TypeError) return t("Check your connection and try again.");
  return error instanceof Error ? t(error.message) : t("The request could not be completed.");
}

export function formatTime(value: number | string | null) {
  if (value === null) return "—";
  return new Date(typeof value === "number" ? value * 1000 : value)
    .toLocaleString(locale, {dateStyle: "medium", timeStyle: "short"});
}

export function formatMinorUnits(value: number, minorUnits: number) {
  const digits = String(value).padStart(minorUnits + 1, "0");
  return minorUnits === 0 ? digits : digits.slice(0, -minorUnits) + "." + digits.slice(-minorUnits);
}

export function money(value: number, currency: string, minorUnits: number) {
  return formatMinorUnits(value, minorUnits) + " " + currency.toUpperCase();
}

export function parseMinorUnits(input: string, minorUnits: number) {
  const amount = input.trim();
  const [integer, decimal = ""] = amount.split(".");
  if (!/^\d+(\.\d+)?$/.test(amount) || decimal.length > minorUnits) {
    throw new Error(minorUnits === 0 ? t("Enter a whole amount.") : t("Enter an amount with up to {digits} decimal places.", {digits: minorUnits}));
  }
  const value = BigInt(integer + decimal.padEnd(minorUnits, "0"));
  if (value <= 0n || value > BigInt(Number.MAX_SAFE_INTEGER)) {
    throw new Error("The amount is outside the supported range.");
  }
  return Number(value);
}

export function tokenAmount(value: string) {
  const digits = value.padStart(7, "0");
  const fraction = digits.slice(-6).replace(/0+$/, "");
  return digits.slice(0, -6) + (fraction ? "." + fraction : "");
}
