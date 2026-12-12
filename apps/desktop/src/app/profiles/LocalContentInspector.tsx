import type { ReactNode } from "react";
import { useLocale, useTranslate } from "../../shared/i18n/LocaleProvider";
import type { TranslationKey } from "../../shared/i18n/messages";
import type {
  LocalCompatibility,
  LocalIdentification,
} from "../../shared/ipc/local-content";
import type { ProfileInstalledEntryDto } from "../../shared/ipc/preview";
import { ContextPanel, Icon } from "../../shared/ui/Spatial";
import { localTitle } from "./local-content-view";
import type { World } from "./local-content-view";

export const sourceNames = {
  modrinth: "Modrinth",
  curseforge: "CurseForge",
  local: "Local",
};

export function localSource(entry: ProfileInstalledEntryDto) {
  return entry.project ? sourceNames[entry.project.source] : undefined;
}

export function LocalContentInspector({
  entry,
  world,
  onClose,
  children,
  compatibility,
  results,
}: {
  entry?: ProfileInstalledEntryDto;
  world?: World;
  onClose: () => void;
  children: ReactNode;
  compatibility?: LocalCompatibility;
  results?: LocalIdentification[];
}) {
  const t = useTranslate();
  const locale = useLocale();
  const unknown = t("local.unknown");
  const actual = entry?.actual_sha256;
  const expected = entry?.expected_sha256;
  const integrity =
    actual && expected
      ? actual === expected
        ? "match"
        : "different"
      : actual
        ? "hashed"
        : "unknown";
  const values: [TranslationKey, ReactNode][] = entry
    ? [
        ["local.filename", entry.filename],
        ["local.version", entry.version_number ?? unknown],
        [
          "local.size",
          entry.size_bytes === null
            ? unknown
            : new Intl.NumberFormat(locale, {
                style: "unit",
                unit: "byte",
                unitDisplay: "short",
              }).format(entry.size_bytes),
        ],
        [
          "local.kind",
          typeof entry.content_kind === "string" &&
          entry.content_kind !== "modpack"
            ? t(`local.kind.${entry.content_kind}`)
            : unknown,
        ],
        ["local.source", localSource(entry) ?? unknown],
        ["local.origin", t(`local.origin.${entry.origin}`)],
        ...(entry.provenance.official_url
          ? [
              ["local.sourceRecord", entry.provenance.official_url] as [
                TranslationKey,
                ReactNode,
              ],
            ]
          : []),
        ["local.status", t(`local.status.${entry.status}`)],
        [
          "local.activity",
          entry.present_on_disk
            ? t(entry.enabled ? "local.enabled" : "local.disabled")
            : unknown,
        ],
        [
          "local.reliability",
          t(`local.reliability.${entry.metadata_reliability}`),
        ],
        ["local.pin", t(`local.pin.${entry.pin}`)],
        [
          "local.compatibility",
          compatibility ? t(`local.compatibility.${compatibility}`) : unknown,
        ],
        ["local.integrity", t(`local.integrity.${integrity}`)],
        ...(actual
          ? [
              ["local.sha256", <code>{actual}</code>] as [
                TranslationKey,
                ReactNode,
              ],
            ]
          : []),
        ["local.modIds", entry.declared_mod_ids.join(", ") || unknown],
      ]
    : world
      ? [
          ["local.kind", t("local.kind.world")],
          ["local.status", t(`local.world.${world.status}`)],
        ]
      : [];

  return (
    <ContextPanel
      className="local-inspector"
      aria-labelledby="local-inspector-title"
      onKeyDown={(event) => {
        if (event.key !== "Escape" || event.defaultPrevented) return;
        event.preventDefault();
        onClose();
      }}
    >
      <div className="local-inspector-heading">
        <h3 id="local-inspector-title" tabIndex={-1}>
          <Icon name="layers" />
          {entry ? localTitle(entry) : world?.name}
        </h3>
        <button
          type="button"
          className="ui-icon-button"
          aria-label={t("local.closeDetails")}
          onClick={onClose}
        >
          ×
        </button>
      </div>
      <dl className="profile-facts">
        {values.map(([label, value]) => (
          <div key={label}>
            <dt>{t(label)}</dt>
            <dd>{value}</dd>
          </div>
        ))}
      </dl>
      {results && (
        <section aria-label={t("local.lookup")}>
          <ul className="local-lookup-results" aria-live="polite">
            {results.map((result) => (
              <li key={result.source}>
                <strong>{sourceNames[result.source]}</strong>
                <span>{t(`local.lookup.${result.confidence}`)}</span>
                {result.project && (
                  <small>
                    {t("local.projectId")} {result.project.id}
                  </small>
                )}
                {result.file && (
                  <small>
                    {t("local.fileId")} {result.file.external_file}
                  </small>
                )}
              </li>
            ))}
          </ul>
        </section>
      )}
      {children}
    </ContextPanel>
  );
}
