import {useSyncExternalStore} from "react";
import {messages} from "./messages";

export const languages = ["English", "简体中文", "繁體中文", "日本語", "한국어", "Русский"];
export const locales = ["en", "zh-CN", "zh-TW", "ja", "ko", "ru"];
export const themes = ["System", "Light", "Dark"] as const;

function preference<T extends string>(key: string, allowed: readonly T[], fallback: T): T {
  try {
    const saved = localStorage.getItem("crabpay.dashboard." + key);
    const match = allowed.find(value => value === saved);
    if (match) return match;
  } catch { /* Private browsing. */ }
  return fallback;
}

function detect() {
  const code = typeof navigator === "undefined" ? "en" : navigator.language || "en";
  if (/^zh/i.test(code)) return /TW|HK|MO|Hant/i.test(code) ? "zh-TW" : "zh-CN";
  return locales.find(value => value === code.split("-")[0]) ?? "en";
}

export let locale = preference("language", locales, detect());
let theme = preference("theme", themes, "System");
const listeners = new Set<() => void>();
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}
const snapshot = () => locale + theme;
export function usePreferences() {
  useSyncExternalStore(subscribe, snapshot, snapshot);
  return {locale, theme};
}

export function t(key: string, values?: Record<string, string | number>): string {
  const template = locale === "en" ? key : (Object.hasOwn(messages, key) ? messages[key][locales.indexOf(locale) - 1] : key);
  return values ? template.replace(/\{(\w+)\}/g, (token, name) => String(values[name] ?? token)) : template;
}

function apply() {
  document.documentElement.lang = locale;
  document.title = t("Merchant dashboard") + " · CrabPay";
  document.documentElement.dataset.theme = theme === "System"
    ? (window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light")
    : theme.toLowerCase();
}

export function setPreference(key: "language" | "theme", value: string) {
  if (key === "language") locale = value;
  else theme = themes.find(name => name === value) ?? "System";
  try { localStorage.setItem("crabpay.dashboard." + key, value); } catch { /* Session only. */ }
  apply();
  listeners.forEach(listener => listener());
}

export function initPreferences() {
  apply();
  window.matchMedia("(prefers-color-scheme: dark)").addEventListener("change", apply);
}
