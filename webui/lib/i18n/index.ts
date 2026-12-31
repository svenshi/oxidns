/*
 * SPDX-FileCopyrightText: 2026 Sven Shi
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

import { WEBUI } from "./keys";
import type { Locale, TranslationParams, TranslationTree } from "./types";
import { LOCALES } from "./types";
import { zhCNWebui } from "./locales/zh-CN/webui";
import { zhCNPluginDefined } from "./locales/zh-CN/plugin-defined";
import { zhCNDocs } from "./locales/zh-CN/docs";
import { enUSWebui } from "./locales/en-US/webui";
import { enUSPluginDefined } from "./locales/en-US/plugin-defined";
import { enUSDocs } from "./locales/en-US/docs";
import { ruRUWebui } from "./locales/ru-RU/webui";
import { ruRUPluginDefined } from "./locales/ru-RU/plugin-defined";
import { ruRUDocs } from "./locales/ru-RU/docs";

export { LOCALES, WEBUI };
export type { Locale, TranslationParams } from "./types";

export const DEFAULT_LOCALE: Locale = "zh-CN";
export const LOCALE_STORAGE_KEY = "oxidns.locale";

const LOCALE_FALLBACKS: Record<Locale, Locale | null> = {
  "zh-CN": null,
  "en-US": "zh-CN",
  "ru-RU": "en-US",
};

export function getLocaleFallbackChain(locale: Locale): Locale[] {
  const chain: Locale[] = [];
  let current: Locale | null = locale;
  while (current && !chain.includes(current)) {
    chain.push(current);
    current = LOCALE_FALLBACKS[current];
  }
  return chain;
}

export function getNextLocale(locale: Locale): Locale {
  const index = LOCALES.indexOf(locale);
  return LOCALES[(index + 1) % LOCALES.length];
}

export const localeLabels: Record<Locale, string> = {
  "zh-CN": "简体中文",
  "en-US": "English",
  "ru-RU": "Русский",
};

export const resources = {
  "zh-CN": {
    webui: zhCNWebui,
    plugin: zhCNPluginDefined,
    docs: zhCNDocs,
  },
  "en-US": {
    webui: enUSWebui,
    plugin: enUSPluginDefined,
    docs: enUSDocs,
  },
  "ru-RU": {
    webui: ruRUWebui,
    plugin: ruRUPluginDefined,
    docs: ruRUDocs,
  },
} as const satisfies Record<
  Locale,
  Record<"webui" | "plugin" | "docs", TranslationTree>
>;

export function isSupportedLocale(value: string | null): value is Locale {
  return LOCALES.includes(value as Locale);
}

export function getClientLocale(): Locale {
  if (typeof window === "undefined") return DEFAULT_LOCALE;
  try {
    const stored = window.localStorage.getItem(LOCALE_STORAGE_KEY);
    return isSupportedLocale(stored) ? stored : DEFAULT_LOCALE;
  } catch {
    return DEFAULT_LOCALE;
  }
}

export function tClient(key: string, params?: TranslationParams): string {
  return t(getClientLocale(), key, params);
}

export function t(
  locale: Locale,
  key: string,
  params?: TranslationParams,
): string {
  let value: string | undefined;
  for (const candidate of getLocaleFallbackChain(locale)) {
    value = lookup(resources[candidate], key);
    if (value !== undefined) break;
  }
  return interpolate(value ?? key, params);
}

export function getResourceValue(
  locale: Locale,
  namespace: "webui" | "plugin" | "docs",
  path: string,
): string | undefined {
  for (const candidate of getLocaleFallbackChain(locale)) {
    const value = lookup(resources[candidate][namespace], path);
    if (value !== undefined) return value;
  }
  return undefined;
}

export function getAllResourceValues(
  namespace: "webui" | "plugin" | "docs",
  path: string,
): string[] {
  const values = LOCALES.map((locale) =>
    lookup(resources[locale][namespace], path),
  );
  return [
    ...new Set(values.filter((value): value is string => Boolean(value))),
  ];
}

function lookup(root: TranslationTree, key: string): string | undefined {
  const parts = key.split(".");
  const direct = lookupParts(root, parts);
  if (direct) return direct;
  if (parts[0] === "webui" || parts[0] === "plugin" || parts[0] === "docs") {
    return lookupParts(root, parts.slice(1));
  }
  return undefined;
}

function lookupParts(
  root: TranslationTree,
  parts: string[],
): string | undefined {
  let current: string | TranslationTree | undefined = root;
  for (const part of parts) {
    if (!current || typeof current === "string") return undefined;
    current = current[part];
  }
  return typeof current === "string" ? current : undefined;
}

function interpolate(value: string, params?: TranslationParams): string {
  if (!params) return value;
  return value.replace(/\{([a-zA-Z0-9_]+)\}/g, (match, key) => {
    const next = params[key];
    return next === null || next === undefined ? match : String(next);
  });
}
