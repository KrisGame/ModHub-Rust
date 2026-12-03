import { createInstance } from "i18next";
import type { Language } from "../ipc/settings";
import { en, ru } from "./messages";
import type { TranslationKey } from "./messages";

export type Locale = "ru" | "en";
export const fallbackLocale: Locale = "en";
const translations = createInstance();
void translations.init({
  resources: { en: { translation: en }, ru: { translation: ru } },
  lng: fallbackLocale,
  fallbackLng: fallbackLocale,
  keySeparator: false,
  initAsync: false,
  returnEmptyString: false,
});

export function resolveLocale(
  language: Language,
  preferences: readonly string[],
): Locale {
  if (language !== "system") return language;
  for (const tag of preferences) {
    try {
      const { language } = new Intl.Locale(tag);
      if (language === "en" || language === "ru") return language;
    } catch {
      // Ignore malformed locale tags.
    }
  }
  return fallbackLocale;
}

export function systemLocale(): Locale {
  return resolveLocale("system", [...navigator.languages, navigator.language]);
}

export function translate(locale: Locale, key: TranslationKey): string {
  return translations.t(key, { lng: locale, defaultValue: en[key] });
}

export function localizationFormats(locale: Locale) {
  return {
    number: new Intl.NumberFormat(locale),
    date: new Intl.DateTimeFormat(locale, { dateStyle: "medium" }),
    time: new Intl.DateTimeFormat(locale, { timeStyle: "short" }),
    plural: new Intl.PluralRules(locale),
  };
}
