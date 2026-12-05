import { useTranslate } from "../shared/i18n/LocaleProvider";
import { sourceIdKey } from "../shared/ipc/catalog";
import type {
  AssessedRelationship,
  ReverseRelationships,
} from "../shared/ipc/project";
import { kindLabels } from "./CatalogFilters";
import { ProjectLink } from "./ProjectDescription";

const labels = {
  required: "projectRequired",
  optional: "projectOptional",
  incompatible: "projectIncompatible",
  embedded: "projectEmbedded",
  recommended: "relationRecommended",
  addon: "relationAddon",
  dependent: "relationReverse",
  mention: "relationMention",
  ambiguous: "relationAmbiguous",
  not_required: "relationNotRequired",
} as const;

const statuses = {
  declared: "relationDeclared",
  confirmed: "relationConfirmed",
  inferred: "relationInferred",
  unknown: "relationUnknown",
  contradictory: "relationContradictory",
} as const;

const sources = {
  official_api: "relationOfficialApi",
  file_metadata: "relationFileMetadata",
  local_descriptor: "relationLocalDescriptor",
  official_link: "relationOfficialLink",
  project_description: "relationProjectDescription",
} as const;

export function RelationshipList({
  entries,
  reverse = false,
}: {
  entries: AssessedRelationship[];
  reverse?: boolean;
}) {
  const t = useTranslate();
  return (
    <ul>
      {entries.map((entry, index) => {
        const project = reverse ? entry.origin.project : entry.target.project;
        const artifact = reverse
          ? entry.origin.artifact
          : entry.target.artifact;
        const locator =
          artifact?.scope === "file"
            ? `${sourceIdKey(artifact.id.version)} / ${artifact.id.external_file}`
            : artifact && sourceIdKey(artifact.id);
        return (
          <li key={index}>
            {typeof entry.kind === "string"
              ? t(labels[entry.kind])
              : entry.kind.unknown}
            {" · "}
            {!reverse && entry.label && <>{entry.label} · </>}
            {project ? (
              <code>{sourceIdKey(project)}</code>
            ) : (
              !locator &&
              t(
                entry.identity_reason === "ambiguous_title"
                  ? "relationAmbiguousTarget"
                  : "relationUnresolved",
              )
            )}
            {locator && (
              <>
                {" "}
                · <code>{locator}</code>
              </>
            )}
            {entry.target.filename && <> · {entry.target.filename}</>}
            {entry.target.declared_mod_id && (
              <>
                {" "}
                · <code>{entry.target.declared_mod_id}</code>
              </>
            )}
            {entry.context.version_constraint && (
              <>
                {" "}
                · <code>{entry.context.version_constraint}</code>
              </>
            )}
            <div>
              {t("relationExistence")} — {t(statuses[entry.existence])}
              {" · "}
              {t("relationType")} — {t(statuses[entry.kind_status])}
            </div>
            <details>
              <summary>{t("relationEvidence")}</summary>
              <ul>
                {entry.evidence.map((item, itemIndex) => (
                  <li key={itemIndex}>
                    {Object.hasOwn(sources, item.source)
                      ? t(sources[item.source as keyof typeof sources])
                      : item.source}
                    {item.locator?.startsWith("https://") ? (
                      <>
                        {" "}
                        ·{" "}
                        <ProjectLink url={item.locator}>
                          {t("projectWebsite")}
                        </ProjectLink>
                      </>
                    ) : (
                      item.locator && <> · {item.locator}</>
                    )}
                  </li>
                ))}
              </ul>
            </details>
          </li>
        );
      })}
    </ul>
  );
}

export function ReverseRelationshipList({
  data,
}: {
  data?: ReverseRelationships;
}) {
  const t = useTranslate();
  const groups = new Map<string, AssessedRelationship[]>();
  for (const entry of data?.entries ?? []) {
    const kind = entry.origin_kind;
    const label =
      typeof kind === "string" && Object.hasOwn(kindLabels, kind)
        ? t(kindLabels[kind as keyof typeof kindLabels])
        : t("catalogUnknownMetadata");
    const group = groups.get(label);
    if (group) group.push(entry.observation);
    else groups.set(label, [entry.observation]);
  }
  return (
    <section>
      <h3>{t("relationReverse")}</h3>
      <p>
        {t(
          data?.coverage !== "partial"
            ? "projectReverseUnavailable"
            : groups.size
              ? "relationPartial"
              : "relationPartialEmpty",
        )}
      </p>
      {[...groups].map(([label, entries]) => (
        <section key={label}>
          <h4>{label}</h4>
          <RelationshipList entries={entries} reverse />
        </section>
      ))}
      {data?.official_url && (
        <ProjectLink url={data.official_url}>{t("projectWebsite")}</ProjectLink>
      )}
    </section>
  );
}
