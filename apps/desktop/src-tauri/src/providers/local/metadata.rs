use serde_json::{Value, json};

use super::*;

struct Descriptor {
    path: String,
    loader: Loader,
    raw: Value,
}

pub(super) fn normalize(
    archive: archive::Archive,
    filename: &str,
    size: u64,
    digest: String,
    hashes: Vec<FileHash>,
) -> Result<Item, SourceError> {
    let identity = external(format!("sha256:{digest}"))?;
    let id = SourceId::Local(identity.clone());
    let project_id = ProjectId(id.clone());
    let version_id = VersionId(id);
    let mut manifests = Vec::new();
    let mut pack = None;
    for (path, bytes) in archive.descriptors {
        if path == "pack.mcmeta" {
            pack = Some(parse_json(&bytes)?);
            continue;
        }
        let (loader, raw) = match path.as_str() {
            "fabric.mod.json" => (Loader::Fabric, parse_json(&bytes)?),
            "quilt.mod.json" => (Loader::Quilt, parse_json(&bytes)?),
            "META-INF/mods.toml" => (Loader::Forge, parse_toml(&bytes)?),
            "META-INF/neoforge.mods.toml" => (Loader::NeoForge, parse_toml(&bytes)?),
            _ => return Err(SourceError::InvalidResponse),
        };
        manifests.push(Descriptor { path, loader, raw });
    }
    let mut kinds = Vec::new();
    if !manifests.is_empty() {
        kinds.push(ContentKind::Mod);
    }
    if manifests.is_empty()
        && pack
            .as_ref()
            .and_then(|value| value.get("pack"))
            .is_some_and(Value::is_object)
    {
        if archive.resource_pack {
            kinds.push(ContentKind::ResourcePack);
        }
        if archive.data_pack {
            kinds.push(ContentKind::DataPack);
        }
    }
    if archive.shaders && manifests.is_empty() {
        kinds.push(ContentKind::ShaderPack);
    }
    let mut title = None;
    let mut versions = Vec::new();
    let mut loaders = Vec::new();
    let mut dependencies = Vec::new();
    let mut declared_mod_ids = Vec::new();
    let mut raw = serde_json::Map::new();
    for descriptor in &manifests {
        collect(
            descriptor,
            &mut title,
            &mut versions,
            &mut dependencies,
            &mut declared_mod_ids,
            &version_id,
        )?;
        if !loaders.contains(&descriptor.loader) {
            loaders.push(descriptor.loader.clone());
        }
        raw.insert(descriptor.path.clone(), descriptor.raw.clone());
    }
    if let Some(pack) = pack {
        raw.insert("pack.mcmeta".into(), pack);
    }
    let version_number = versions.first().and_then(|first| {
        first
            .as_ref()
            .filter(|_| versions.iter().all(|version| version == first))
            .cloned()
    });
    // Only use a single, explicit Minecraft equality constraint as an
    // exact version. Ranges, disjunctions and mixed manifests stay evidence.
    let game_versions = if manifests.len() == 1 && versions.len() == 1 {
        let mut minecraft = dependencies.iter().filter(|edge| {
            edge.provenance
                .source_metadata
                .get("declared_id")
                .and_then(Value::as_str)
                == Some("minecraft")
        });
        let first = minecraft.next();
        if minecraft.next().is_none() {
            first
                .filter(|edge| edge.kind == DependencyKind::Required)
                .and_then(|edge| edge.constraint.as_deref())
                .and_then(|range| exact_game_version(range, &manifests[0].loader))
                .map(|value| external(value.into()).map(|key| vec![GameVersion(key)]))
                .transpose()?
        } else {
            None
        }
    } else {
        None
    };
    let provenance = |metadata| Provenance {
        api_version: None,
        fetched_at_unix_ms: None,
        official_url: None,
        source_metadata: metadata,
    };
    let project = Project {
        id: project_id.clone(),
        title: title.unwrap_or_else(|| filename.into()),
        slug: None,
        summary: None,
        kinds: (!kinds.is_empty()).then_some(kinds),
        categories: None,
        game_versions: game_versions.clone(),
        loaders: (!loaders.is_empty()).then_some(loaders.clone()),
        license: None,
        provenance: provenance([("descriptors".into(), Value::Object(raw))].into()),
    };
    let version = Version {
        id: version_id.clone(),
        project: project_id,
        name: None,
        version_number,
        game_versions,
        loaders: (!loaders.is_empty()).then_some(loaders),
        channel: None,
        published_at_unix_ms: None,
        provenance: provenance(Default::default()),
    };
    let file = File {
        id: FileId {
            version: version_id,
            external_file: identity,
        },
        filename: filename.into(),
        size_bytes: Some(size),
        hashes: Some(hashes),
        primary: None,
        download: DownloadAccess::Blocked,
        provenance: provenance(Default::default()),
    };
    for dependency in &mut dependencies {
        dependency.origin_file = Some(file.id.clone());
    }
    Ok(Item {
        project,
        version,
        file,
        dependencies,
        declared_mod_ids,
    })
}

fn exact_game_version<'a>(range: &'a str, loader: &Loader) -> Option<&'a str> {
    let value = match loader {
        Loader::Forge | Loader::NeoForge => range.strip_prefix('[')?.strip_suffix(']')?,
        Loader::Fabric => range.strip_prefix('=').unwrap_or(range),
        Loader::Quilt => range.strip_prefix('=')?,
        Loader::Other(_) => return None,
    };
    let segments: Vec<_> = value.split('.').collect();
    (segments.len() >= 2
        && segments
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())))
    .then_some(value)
}

fn parse_json(bytes: &[u8]) -> Result<Value, SourceError> {
    let json: Value = serde_json::from_slice(bytes).map_err(|_| SourceError::InvalidResponse)?;
    if !json.is_object() {
        return Err(SourceError::InvalidResponse);
    }
    Ok(json)
}

fn parse_toml(bytes: &[u8]) -> Result<Value, SourceError> {
    let text = std::str::from_utf8(bytes).map_err(|_| SourceError::InvalidResponse)?;
    let value: toml::Table = toml::from_str(text).map_err(|_| SourceError::InvalidResponse)?;
    serde_json::to_value(value).map_err(|_| SourceError::InvalidResponse)
}

fn collect(
    descriptor: &Descriptor,
    title: &mut Option<String>,
    versions: &mut Vec<Option<String>>,
    dependencies: &mut Vec<Dependency>,
    declared_mod_ids: &mut Vec<String>,
    origin: &VersionId,
) -> Result<(), SourceError> {
    let raw = &descriptor.raw;
    match descriptor.loader {
        Loader::Fabric => {
            if !raw
                .get("schemaVersion")
                .is_none_or(|value| value.as_u64() == Some(1))
            {
                return Ok(());
            }
            push_mod_id(raw.get("id").and_then(Value::as_str), declared_mod_ids);
            add_mod(raw, "name", title, versions);
            for (name, kind) in [
                ("depends", DependencyKind::Required),
                ("recommends", DependencyKind::Other("recommended".into())),
                ("suggests", DependencyKind::Optional),
                ("breaks", DependencyKind::Incompatible),
                ("conflicts", DependencyKind::Other("conflicts".into())),
            ] {
                if let Some(entries) = raw.get(name).and_then(Value::as_object) {
                    for (id, value) in entries {
                        dependencies.push(edge(
                            origin,
                            descriptor,
                            kind.clone(),
                            Some(id),
                            Some(value),
                            value,
                        ));
                    }
                }
            }
        }
        Loader::Quilt => {
            if !raw
                .get("schema_version")
                .is_none_or(|value| value.as_u64() == Some(1))
            {
                return Ok(());
            }
            let loader = raw
                .get("quilt_loader")
                .filter(|value| value.is_object())
                .ok_or(SourceError::InvalidResponse)?;
            push_mod_id(loader.get("id").and_then(Value::as_str), declared_mod_ids);
            add_mod(loader, "id", title, versions);
            if let Some(name) = loader
                .pointer("/metadata/name")
                .and_then(Value::as_str)
                .filter(|name| !name.trim().is_empty())
            {
                *title = Some(name.into());
            }
            for (field, kind) in [
                ("depends", DependencyKind::Required),
                ("breaks", DependencyKind::Incompatible),
            ] {
                let Some(value) = loader.get(field) else {
                    continue;
                };
                if let Some(entries) = value.as_array() {
                    for entry in entries {
                        quilt_edge(origin, descriptor, kind.clone(), entry, dependencies);
                    }
                } else {
                    quilt_edge(origin, descriptor, kind, value, dependencies);
                }
            }
        }
        Loader::Forge | Loader::NeoForge => {
            let mods = raw
                .get("mods")
                .and_then(Value::as_array)
                .ok_or(SourceError::InvalidResponse)?;
            for entry in mods {
                add_mod(entry, "displayName", title, versions);
                let Some(mod_id) = entry.get("modId").and_then(Value::as_str) else {
                    continue;
                };
                push_mod_id(Some(mod_id), declared_mod_ids);
                for dependency in raw
                    .get("dependencies")
                    .and_then(|table| table.get(mod_id))
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let kind = match dependency.get("type").and_then(Value::as_str) {
                        Some("required") => DependencyKind::Required,
                        Some("optional") => DependencyKind::Optional,
                        Some("incompatible") => DependencyKind::Incompatible,
                        Some(other) => DependencyKind::Other(other.into()),
                        None if descriptor.loader == Loader::NeoForge
                            && dependency.get("type").is_none()
                            && dependency.get("mandatory").is_none() =>
                        {
                            DependencyKind::Required
                        }
                        None => match dependency.get("mandatory").and_then(Value::as_bool) {
                            Some(true) => DependencyKind::Required,
                            Some(false) => DependencyKind::Optional,
                            None => DependencyKind::Other("unspecified".into()),
                        },
                    };
                    let mut edge = edge(
                        origin,
                        descriptor,
                        kind,
                        dependency.get("modId").and_then(Value::as_str),
                        dependency.get("versionRange"),
                        dependency,
                    );
                    edge.provenance
                        .source_metadata
                        .insert("declaring_mod".into(), mod_id.into());
                    dependencies.push(edge);
                }
            }
        }
        Loader::Other(_) => {}
    }
    Ok(())
}

fn push_mod_id(raw: Option<&str>, out: &mut Vec<String>) {
    if let Some(id) = raw
        .map(str::trim)
        .filter(|id| !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control))
        && !out.iter().any(|existing| existing == id)
    {
        out.push(id.to_owned());
    }
}

fn add_mod(
    value: &Value,
    label: &str,
    title: &mut Option<String>,
    versions: &mut Vec<Option<String>>,
) {
    if title.is_none() {
        *title = value
            .get(label)
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .map(str::to_owned);
    }
    versions.push(
        value
            .get("version")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|version| {
                !version.is_empty()
                    && version.len() <= 128
                    && !version.contains("${")
                    && !version.chars().any(char::is_control)
            })
            .map(str::to_owned),
    );
}

fn quilt_edge(
    origin: &VersionId,
    descriptor: &Descriptor,
    kind: DependencyKind,
    entry: &Value,
    dependencies: &mut Vec<Dependency>,
) {
    // Quilt arrays/groups and conditional dependencies remain source evidence.
    let id = entry
        .as_str()
        .or_else(|| entry.get("id").and_then(Value::as_str));
    let kind = if id.is_none() || entry.get("unless").is_some() {
        DependencyKind::Other("conditional".into())
    } else if entry.get("optional").and_then(Value::as_bool) == Some(true)
        && kind == DependencyKind::Required
    {
        DependencyKind::Optional
    } else {
        kind
    };
    dependencies.push(edge(
        origin,
        descriptor,
        kind,
        id,
        entry.get("versions"),
        entry,
    ));
}

fn edge(
    origin: &VersionId,
    descriptor: &Descriptor,
    kind: DependencyKind,
    id: Option<&str>,
    range: Option<&Value>,
    raw: &Value,
) -> Dependency {
    let source_metadata = [
        ("descriptor".into(), json!(descriptor.path)),
        ("declared_id".into(), json!(id)),
        ("declaration".into(), raw.clone()),
    ]
    .into();
    Dependency {
        origin: origin.clone(),
        origin_file: None,
        kind,
        target_project: None,
        target_version: None,
        filename: None,
        constraint: range.map(|value| {
            value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned)
        }),
        provenance: Provenance {
            api_version: None,
            fetched_at_unix_ms: None,
            official_url: None,
            source_metadata,
        },
    }
}
