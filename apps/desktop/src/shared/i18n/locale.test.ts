import { expect, it } from "vitest";
import { createAppError } from "../ipc/app-error";
import { localizationFormats, resolveLocale, translate } from "./locale";
import { en, ru } from "./messages";

it("resolves region variants, preferred languages, manual settings and fallback", () => {
  expect(resolveLocale("system", ["ru-RU"])).toBe("ru");
  expect(resolveLocale("system", ["de-DE", "en-GB"])).toBe("en");
  expect(resolveLocale("system", ["-bad", "es-419"])).toBe("en");
  expect(resolveLocale("system", [])).toBe("en");
  expect(resolveLocale("ru", ["en-US"])).toBe("ru");
});

it("resolves every bundled key in both dictionaries, including stable error keys", () => {
  expect(Object.keys(en).sort()).toEqual(Object.keys(ru).sort());
  for (const key of Object.keys(en) as Array<keyof typeof en>) {
    expect(translate("en", key)).toBe(en[key]);
    expect(translate("ru", key)).toBe(ru[key]);
  }
  const error = createAppError("SETTINGS_WRITE_FAILED", "ipc-42");
  expect(translate("en", error.message_key)).toBe("Could not save settings.");
});

it("uses locale-aware number, date, time and plural rules", () => {
  const english = localizationFormats("en");
  const russian = localizationFormats("ru");
  expect(english.number.format(1.5)).toBe("1.5");
  expect(russian.number.format(1.5)).toBe("1,5");
  const date = new Date(2026, 11, 3, 17, 30);
  expect(english.date.format(date)).not.toBe(russian.date.format(date));
  expect(english.time.format(date)).not.toBe(russian.time.format(date));
  expect([1, 2, 5].map((count) => russian.plural.select(count))).toEqual([
    "one",
    "few",
    "many",
  ]);
  expect([1, 2, 5].map((count) => english.plural.select(count))).toEqual([
    "one",
    "other",
    "other",
  ]);
});
