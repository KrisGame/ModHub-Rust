import { createContext, useContext, useLayoutEffect } from "react";
import type { ReactNode } from "react";
import { systemLocale, translate } from "./locale";
import type { Locale } from "./locale";
import type { TranslationKey } from "./messages";

const LocaleContext = createContext<Locale>(systemLocale());

export function LocaleProvider({
  locale,
  children,
}: {
  locale: Locale;
  children: ReactNode;
}) {
  useLayoutEffect(() => {
    document.documentElement.lang = locale;
  }, [locale]);
  return (
    <LocaleContext.Provider value={locale}>{children}</LocaleContext.Provider>
  );
}

export function useLocale() {
  return useContext(LocaleContext);
}

export function useTranslate() {
  const locale = useLocale();
  return (key: TranslationKey) => translate(locale, key);
}
