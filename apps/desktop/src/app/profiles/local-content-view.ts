import type { LocalContentKind } from "../../shared/ipc/local-content";
import type { ProfileWorlds } from "../../shared/ipc/drafts";
import type { ProfileInstalledEntryDto } from "../../shared/ipc/preview";

export const categories = [
  "mod",
  "resource_pack",
  "shader_pack",
  "data_pack",
  "world",
] as const;
export type Category = LocalContentKind | "world";
export const sorts = ["name", "size", "status"] as const;
export const activities = ["all", "enabled", "disabled"] as const;
export const origins = ["all", "managed", "manual", "unknown"] as const;
export const statuses = [
  "all",
  "managed",
  "manual",
  "untracked",
  "locally_modified",
  "missing",
  "disabled",
] as const;
export type World = ProfileWorlds["worlds"][number];

export interface LocalView {
  category: Category;
  query: string;
  sort: (typeof sorts)[number];
  activity: (typeof activities)[number];
  origin: (typeof origins)[number];
  status: (typeof statuses)[number];
  mode: "list" | "table";
  world: string;
  selected: string;
}

export const defaultLocalView: LocalView = {
  category: "mod",
  query: "",
  sort: "name",
  activity: "all",
  origin: "all",
  status: "all",
  mode: "list",
  world: "",
  selected: "",
};

export function localTitle(entry: ProfileInstalledEntryDto) {
  return entry.metadata_title || entry.filename;
}

export function selectLocalFiles(
  entries: readonly ProfileInstalledEntryDto[],
  view: LocalView,
  locale: string,
) {
  const query = view.query.trim().toLocaleLowerCase(locale);
  const collator = new Intl.Collator(locale, {
    numeric: true,
    sensitivity: "base",
  });
  const compareName = (
    a: ProfileInstalledEntryDto,
    b: ProfileInstalledEntryDto,
  ) =>
    collator.compare(localTitle(a), localTitle(b)) ||
    collator.compare(a.relative_path, b.relative_path);
  const noSize = -1;
  return entries
    .filter(
      (entry) =>
        entry.content_kind === view.category &&
        (view.category !== "data_pack" ||
          entry.relative_path.startsWith(`saves/${view.world}/datapacks/`)) &&
        (view.activity === "all" ||
          (entry.present_on_disk &&
            entry.enabled === (view.activity === "enabled"))) &&
        (view.origin === "all" || entry.origin === view.origin) &&
        (view.status === "all" || entry.status === view.status) &&
        (!query ||
          [
            localTitle(entry),
            entry.filename,
            entry.version_number,
            ...entry.declared_mod_ids,
          ].some((value) => value?.toLocaleLowerCase(locale).includes(query))),
    )
    .sort((a, b) => {
      if (view.sort === "size") {
        return (
          (b.size_bytes ?? noSize) - (a.size_bytes ?? noSize) ||
          compareName(a, b)
        );
      }
      if (view.sort === "status")
        return a.status.localeCompare(b.status) || compareName(a, b);
      return compareName(a, b);
    });
}

export function selectLocalWorlds(
  worlds: readonly World[],
  view: LocalView,
  locale: string,
) {
  const query = view.query.trim().toLocaleLowerCase(locale);
  const collator = new Intl.Collator(locale, {
    numeric: true,
    sensitivity: "base",
  });
  return worlds
    .filter((world) => world.name.toLocaleLowerCase(locale).includes(query))
    .sort(
      (a, b) =>
        (view.sort === "status" ? a.status.localeCompare(b.status) : 0) ||
        collator.compare(a.name, b.name),
    );
}
