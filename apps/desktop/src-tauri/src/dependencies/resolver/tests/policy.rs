use std::{collections::BTreeSet, num::NonZeroU32};

use super::{compatibility::inputs, *};
use crate::dependencies::{
    compatibility::{Code, Field},
    discovery::DiscoveryCatalog,
    resolver::preview::{
        AlternativeChange, ChannelPolicy, DownloadEstimate, FileAction, InstallPlan,
        InstallationPolicy, ManualDownload, ManualReason, PlanStatus, RelationshipChoice,
    },
};

fn cf_project(id: u32) -> ProjectId {
    ProjectId(SourceId::Curseforge(NonZeroU32::new(id).unwrap()))
}

fn cf_version(id: u32) -> VersionId {
    VersionId(SourceId::Curseforge(NonZeroU32::new(id).unwrap()))
}

fn cf_details(
    project_id: u32,
    version_id: u32,
    order: u64,
    dependencies: Vec<Dependency>,
) -> VersionDetails {
    let id = cf_version(version_id);
    let mut file = jar(&id, "cf-mod.jar");
    file.size_bytes = Some(1_024);
    file.download = DownloadAccess::Direct {
        url: format!("https://mediafilez.forgecdn.net/files/{version_id}/cf-mod.jar"),
    };
    VersionDetails {
        files: vec![file],
        version: Version {
            id,
            project: cf_project(project_id),
            name: None,
            version_number: Some(order.to_string()),
            game_versions: Some(vec![GameVersion(key("1.20.1"))]),
            loaders: Some(vec![Loader::Fabric]),
            channel: Some(ReleaseChannel::Release),
            published_at_unix_ms: Some(order),
            provenance: Provenance::default(),
        },
        dependencies,
    }
}

fn cf_required(origin_version: u32, target_project: u32) -> Dependency {
    Dependency {
        origin: cf_version(origin_version),
        origin_file: None,
        kind: DependencyKind::Required,
        target_project: Some(cf_project(target_project)),
        target_version: None,
        filename: None,
        constraint: None,
        provenance: Provenance {
            fetched_at_unix_ms: Some(5),
            ..Default::default()
        },
    }
}

fn cf_fixture(versions: impl IntoIterator<Item = VersionDetails>) -> Fixture {
    let mut fixture = Fixture::new(versions);
    fixture.source = Source::Curseforge;
    fixture
}

fn merged_inputs(fixtures: &[&Fixture]) -> Inputs<'static> {
    let mut combined = Inputs {
        loader_version: Some("0.16.4".into()),
        java_version: Some("21.0.2+13".into()),
        side: Some(crate::dependencies::compatibility::Side::Client),
        ..Default::default()
    };
    for fixture in fixtures {
        let one = inputs(fixture);
        combined.metadata.extend(one.metadata);
    }
    combined
}

fn preview_with(
    providers: &[&dyn ContentProvider],
    request: ResolveRequest<'_>,
    inputs: &Inputs<'_>,
    policy: &InstallationPolicy,
    choices: &BTreeSet<RelationshipChoice>,
) -> Result<InstallPlan, SourceError> {
    let resolver = Resolver::new(providers.iter().copied(), ResolveLimits::default()).unwrap();
    tauri::async_runtime::block_on(resolver.preview_installation_with_policy(
        request,
        inputs,
        policy,
        choices,
        CancellationToken::new(),
    ))
}

struct TruncatedFixture {
    inner: Fixture,
}

impl ContentProvider for TruncatedFixture {
    fn source(&self) -> Source {
        self.inner.source()
    }
    fn capabilities(&self) -> &Capabilities {
        self.inner.capabilities()
    }
    fn versions(
        &self,
        id: ProjectId,
        page: PageRequest,
        cancel: CancellationToken,
    ) -> ProviderFuture<'_, Page<Version>> {
        Box::pin(async move {
            let mut result = self.inner.versions(id, page, cancel).await?;
            result.continuation = Continuation::LimitReached;
            Ok(result)
        })
    }
    fn version_details<'a>(
        &'a self,
        id: VersionId,
        scope: &'a mut VersionReadScope,
        cancel: CancellationToken,
    ) -> ProviderFuture<'a, VersionDetails> {
        self.inner.version_details(id, scope, cancel)
    }
    fn search(&self, _: SearchRequest, _: CancellationToken) -> ProviderFuture<'_, Page<Project>> {
        unused(Operation::Search)
    }
    fn project(&self, _: ProjectId, _: CancellationToken) -> ProviderFuture<'_, Project> {
        unused(Operation::Project)
    }
    fn files(&self, _: VersionId, _: CancellationToken) -> ProviderFuture<'_, Vec<File>> {
        unused(Operation::Files)
    }
    fn dependencies(
        &self,
        _: VersionId,
        _: CancellationToken,
    ) -> ProviderFuture<'_, Vec<Dependency>> {
        unused(Operation::Dependencies)
    }
    fn categories(&self, _: CancellationToken) -> ProviderFuture<'_, Vec<Category>> {
        unused(Operation::Categories)
    }
    fn resolve_hash(&self, _: FileHash, _: CancellationToken) -> ProviderFuture<'_, Vec<File>> {
        unused(Operation::ResolveHash)
    }
    fn dependents(
        &self,
        _: ProjectId,
        _: PageRequest,
        _: CancellationToken,
    ) -> ProviderFuture<'_, Page<Project>> {
        unused(Operation::Dependents)
    }
    fn download_metadata(&self, _: FileId, _: CancellationToken) -> ProviderFuture<'_, File> {
        unused(Operation::DownloadMetadata)
    }
}

#[test]
fn excluded_channels_and_sources_are_omitted_and_specific_reasons_survive_other_game_versions() {
    let a = details("a", "a1", 1, vec![required("a1", "b")]);
    let mut b_newer_other_mc = details("b", "b_121", 30, vec![]);
    b_newer_other_mc.version.game_versions = Some(vec![GameVersion(key("1.21"))]);
    b_newer_other_mc.version.channel = Some(ReleaseChannel::Release);
    let mut b_beta = details("b", "b_beta", 25, vec![]);
    b_beta.version.channel = Some(ReleaseChannel::Beta);
    let mut b_alpha = details("b", "b_alpha", 20, vec![]);
    b_alpha.version.channel = Some(ReleaseChannel::Alpha);

    let mr = Fixture::new([a, b_newer_other_mc, b_beta, b_alpha]);
    let inputs = inputs(&mr);
    let roots = [root("a", "a1")];

    // ReleaseOnly must report ChannelExcluded(Beta), not the 1.21 GameVersion mismatch.
    let release_only = preview_with(
        &[&mr],
        request(&roots),
        &inputs,
        &InstallationPolicy::default(),
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(release_only.status(), PlanStatus::PartiallyResolved);
    assert_eq!(release_only.files().len(), 1);
    assert!(release_only.compatibility().findings.iter().any(
        |finding| finding.issue.problem == Problem::ChannelExcluded(Some(ReleaseChannel::Beta))
    ));

    // IncludeBeta picks the Beta release and still excludes Alpha.
    let beta_policy = InstallationPolicy {
        channels: ChannelPolicy::IncludeBeta,
        ..Default::default()
    };
    let with_beta = preview_with(
        &[&mr],
        request(&roots),
        &inputs,
        &beta_policy,
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(with_beta.status(), PlanStatus::FullyResolved);
    assert_eq!(with_beta.files()[1].file.id.version, version("b_beta"));

    // When a compatible Release also exists, IncludeBeta still prefers Release over newer Beta.
    let mut mr_with_release = Fixture::new([
        details("a", "a1", 1, vec![required("a1", "b")]),
        {
            let mut v = details("b", "b_beta_newer", 50, vec![]);
            v.version.channel = Some(ReleaseChannel::Beta);
            v
        },
        details("b", "b_release_older", 10, vec![]),
    ]);
    let mut b_alpha_only = details("c", "c_alpha", 10, vec![]);
    b_alpha_only.version.channel = Some(ReleaseChannel::Alpha);
    mr_with_release.insert(b_alpha_only);
    let inputs_rel = super::compatibility::inputs(&mr_with_release);
    let prefer_release = preview_with(
        &[&mr_with_release],
        request(&roots),
        &inputs_rel,
        &beta_policy,
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(prefer_release.status(), PlanStatus::FullyResolved);
    assert_eq!(
        prefer_release.files()[1].file.id.version,
        version("b_release_older")
    );

    // IncludeAlpha admits Alpha when no Release/Beta is available.
    let c_root = [root("c", "c_alpha")];
    let alpha_blocked = preview_with(
        &[&mr_with_release],
        request(&c_root),
        &inputs_rel,
        &beta_policy,
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(alpha_blocked.status(), PlanStatus::Blocked);
    assert!(alpha_blocked.files().is_empty());
    assert!(
        alpha_blocked
            .compatibility()
            .findings
            .iter()
            .any(|finding| finding.issue.problem
                == Problem::ChannelExcluded(Some(ReleaseChannel::Alpha)))
    );
    let alpha_ok = preview_with(
        &[&mr_with_release],
        request(&c_root),
        &inputs_rel,
        &InstallationPolicy {
            channels: ChannelPolicy::IncludeAlpha,
            ..Default::default()
        },
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(alpha_ok.status(), PlanStatus::FullyResolved);
    assert_eq!(alpha_ok.files().len(), 1);

    // Trusted source exclusion blocks disallowed sources without touching the excluded provider,
    // even when the excluded root would otherwise fail compatibility or provider access.
    let mut cf_bad_mc = cf_details(10, 100, 1, vec![]);
    cf_bad_mc.version.game_versions = Some(vec![GameVersion(key("1.18.2"))]);
    let cf = cf_fixture([cf_bad_mc]);
    let cf_roots = [Selection {
        project: cf_project(10),
        version: cf_version(100),
        file: None,
    }];
    let cf_inputs = merged_inputs(&[&cf]);
    for allowed in [BTreeSet::from([Source::Modrinth]), BTreeSet::new()] {
        let excluded = preview_with(
            &[&cf],
            request(&cf_roots),
            &cf_inputs,
            &InstallationPolicy {
                allowed_sources: Some(allowed),
                ..Default::default()
            },
            &BTreeSet::new(),
        )
        .unwrap();
        assert_eq!(excluded.status(), PlanStatus::Blocked);
        assert!(excluded.files().is_empty());
        assert!(
            excluded
                .compatibility()
                .findings
                .iter()
                .any(|finding| finding.issue.problem == Problem::SourceExcluded(Source::Curseforge))
        );
    }
    assert!(cf.detail_reads.lock().unwrap().is_empty());
    assert!(cf.page_reads.lock().unwrap().is_empty());
}

#[test]
fn permitted_curseforge_manual_route_preserves_exact_ids_url_and_reason_distinct_from_unavailable_and_incomplete()
 {
    let official = "https://www.curseforge.com/minecraft/mc-mods/jei";
    for (raw_reason, expected_reason) in [
        (
            "distribution_restricted",
            ManualReason::DistributionRestricted,
        ),
        ("unknown", ManualReason::SourcePolicyUnverified),
        ("missing_url", ManualReason::DirectUrlMissing),
        ("untrusted_url", ManualReason::DirectUrlRejected),
    ] {
        let root_mod = cf_details(1, 10, 1, vec![cf_required(10, 2)]);
        let mut dep_mod = cf_details(2, 20, 1, vec![]);
        dep_mod.files[0].download = DownloadAccess::Manual {
            official_url: "HTTPS://WWW.CURSEFORGE.COM/minecraft/mc-mods/jei".into(),
        };
        dep_mod.files[0].provenance.source_metadata.insert(
            "download_reason".into(),
            serde_json::Value::String(raw_reason.into()),
        );
        dep_mod.files[0].provenance.source_metadata.insert(
            "opaque".into(),
            serde_json::Value::String("must-be-stripped".into()),
        );
        let expected_file_id = dep_mod.files[0].id.clone();
        let cf = cf_fixture([root_mod, dep_mod]);
        let inputs = merged_inputs(&[&cf]);
        let roots = [Selection {
            project: cf_project(1),
            version: cf_version(10),
            file: None,
        }];
        let plan = preview_with(
            &[&cf],
            request(&roots),
            &inputs,
            &InstallationPolicy::default(),
            &BTreeSet::new(),
        )
        .unwrap();
        assert_eq!(plan.status(), PlanStatus::PartiallyResolved);
        assert_eq!(plan.files().len(), 2);
        assert_eq!(
            plan.download_estimate(),
            DownloadEstimate {
                files: 1,
                known_bytes: 1_024,
                unknown_sizes: 0,
            }
        );
        let manual = &plan.files()[1];
        assert_eq!(
            manual.action,
            FileAction::Manual {
                reason: expected_reason
            }
        );
        assert_eq!(plan.graph().nodes[manual.node].project, cf_project(2));
        assert_eq!(plan.graph().nodes[manual.node].version, cf_version(20));
        assert_eq!(manual.file.id, expected_file_id);
        assert!(
            !manual
                .file
                .provenance
                .source_metadata
                .contains_key("opaque")
        );
        assert_eq!(
            manual.manual_download(),
            Some(ManualDownload {
                file: expected_file_id,
                official_url: official.into(),
                reason: expected_reason,
            })
        );
    }

    // Untrusted manual URLs on CurseForge (bad host, root path, query, control chars, backslash,
    // percent-encoding expansion past 2048 bytes, or unavailable download_reason) are rejected.
    let expanding_url = format!(
        "https://www.curseforge.com/minecraft/mc-mods/{}",
        "я".repeat(400)
    );
    assert!(expanding_url.len() <= 2_048);
    for (bad_url, reason, expected_problem) in [
        (
            "https://evil.example/minecraft/mc-mods/jei",
            "distribution_restricted",
            Problem::AutomaticDownloadForbidden,
        ),
        (
            "https://www.curseforge.com/other/jei",
            "distribution_restricted",
            Problem::AutomaticDownloadForbidden,
        ),
        (
            "https://www.curseforge.com/minecraft/",
            "distribution_restricted",
            Problem::AutomaticDownloadForbidden,
        ),
        (
            "https://www.curseforge.com/minecraft/mc-mods/jei?download=1",
            "distribution_restricted",
            Problem::AutomaticDownloadForbidden,
        ),
        (
            "https://www.curseforge.com/minecraft/mc-mods/jei\n",
            "distribution_restricted",
            Problem::AutomaticDownloadForbidden,
        ),
        (
            "https://www.curseforge.com/minecraft/mc-mods\\jei",
            "distribution_restricted",
            Problem::AutomaticDownloadForbidden,
        ),
        (
            expanding_url.as_str(),
            "distribution_restricted",
            Problem::AutomaticDownloadForbidden,
        ),
        (
            "https://www.curseforge.com/minecraft/mc-mods/jei",
            "unavailable",
            Problem::FileUnavailable,
        ),
    ] {
        let mut bad = cf_details(3, 30, 1, vec![]);
        bad.files[0].download = DownloadAccess::Manual {
            official_url: bad_url.into(),
        };
        bad.files[0].provenance.source_metadata.insert(
            "download_reason".into(),
            serde_json::Value::String(reason.into()),
        );
        let cf = cf_fixture([bad]);
        let roots = [Selection {
            project: cf_project(3),
            version: cf_version(30),
            file: None,
        }];
        let plan = preview_with(
            &[&cf],
            request(&roots),
            &merged_inputs(&[&cf]),
            &InstallationPolicy::default(),
            &BTreeSet::new(),
        )
        .unwrap();
        assert_eq!(plan.status(), PlanStatus::Blocked);
        assert!(plan.files().is_empty());
        assert!(
            plan.compatibility()
                .findings
                .iter()
                .any(|f| f.issue.problem == expected_problem)
        );
    }

    // Explicitly unavailable file (is_available = false -> download_reason = "unavailable")
    // is distinguished from AutomaticDownloadForbidden, DownloadAccessUnknown, and incomplete lists.
    let root_ok = cf_details(1, 10, 1, vec![cf_required(10, 2)]);
    let mut unavail = cf_details(2, 20, 1, vec![]);
    unavail.files[0].download = DownloadAccess::Blocked;
    unavail.files[0].provenance.source_metadata.insert(
        "download_reason".into(),
        serde_json::Value::String("unavailable".into()),
    );
    let cf_unavail = cf_fixture([root_ok, unavail]);
    let roots = [Selection {
        project: cf_project(1),
        version: cf_version(10),
        file: None,
    }];
    let unavail_plan = preview_with(
        &[&cf_unavail],
        request(&roots),
        &merged_inputs(&[&cf_unavail]),
        &InstallationPolicy::default(),
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(unavail_plan.status(), PlanStatus::PartiallyResolved);
    assert_eq!(unavail_plan.files().len(), 1);
    assert!(
        unavail_plan
            .compatibility()
            .findings
            .iter()
            .any(|f| f.issue.problem == Problem::FileUnavailable)
    );

    // Incomplete version pagination is reported separately as IncompleteVersionList.
    let truncated = TruncatedFixture {
        inner: Fixture::new([
            details("a", "a1", 1, vec![required("a1", "b")]),
            details("b", "b1", 1, vec![]),
        ]),
    };
    let mr_roots = [root("a", "a1")];
    let partial = preview_with(
        &[&truncated],
        request(&mr_roots),
        &inputs(&truncated.inner),
        &InstallationPolicy::default(),
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(partial.status(), PlanStatus::PartiallyResolved);
    assert!(
        partial
            .compatibility()
            .findings
            .iter()
            .any(|f| f.issue.problem == Problem::IncompleteVersionList)
    );
}

#[test]
fn optional_recommended_and_discovered_relationships_require_explicit_selection_and_recalculation()
{
    let mut opt = details("opt-mod", "opt1", 1, vec![required("opt1", "opt-lib")]);
    opt.files[0].size_bytes = Some(200);
    let mut opt_lib = details("opt-lib", "optlib1", 1, vec![]);
    opt_lib.files[0].size_bytes = Some(300);
    let mut better_combat = details("better-combat", "bc1", 1, vec![]);
    better_combat.files[0].size_bytes = Some(400);
    let mut cataclysm = details("cataclysm", "cat1", 1, vec![]);
    cataclysm.files[0].size_bytes = Some(500);
    let mut main = details(
        "cataclysmic",
        "c1",
        1,
        vec![dependency("c1", "opt-mod", DependencyKind::Optional)],
    );
    main.files[0].size_bytes = Some(100);
    let fixture = Fixture::new([main, opt, opt_lib, better_combat, cataclysm]);
    let inputs = inputs(&fixture);

    let mut catalog = DiscoveryCatalog::default();
    for (id, slug, title) in [
        ("better-combat", "better-combat", "Better Combat"),
        ("cataclysm", "cataclysm", "Cataclysm"),
        ("other", "other", "Other Mod"),
    ] {
        let item: Project = serde_json::from_value(serde_json::json!({
            "id": {"source": "modrinth", "id": id},
            "title": title,
            "slug": slug,
            "kinds": ["mod"],
            "provenance": {"fetched_at_unix_ms": 100, "source_metadata": {}}
        }))
        .unwrap();
        catalog.observe(&item);
    }
    let observations = catalog.discover(
        &project("cataclysmic"),
        "Requires [Better Combat](https://modrinth.com/mod/better-combat) and recommends [Cataclysm](https://modrinth.com/mod/cataclysm). Compatible with [Other Mod](https://modrinth.com/mod/other).",
        Some(100),
    );
    let roots = [root("cataclysmic", "c1")];

    // Without explicit choices, optional and discovered links never pull targets into files().
    let rev1 = Uuid::new_v4();
    let baseline = preview_with(
        &[&fixture],
        ResolveRequest {
            revision: rev1,
            observations: &observations,
            ..request(&roots)
        },
        &inputs,
        &InstallationPolicy::default(),
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(baseline.status(), PlanStatus::FullyResolved);
    assert_eq!(baseline.files().len(), 1);
    assert_eq!(baseline.download_estimate().known_bytes, 100);
    assert!(baseline.graph().edges.iter().all(|e| !e.selected_by_user));

    let opt_choice = baseline
        .graph()
        .edges
        .iter()
        .find(|e| {
            e.role == EdgeRole::Advisory
                && e.relationship.target.project == Some(project("opt-mod"))
        })
        .map(|e| RelationshipChoice::from(&e.relationship))
        .expect("optional edge");
    let inferred_choice = baseline
        .graph()
        .edges
        .iter()
        .find(|e| {
            e.role == EdgeRole::Inferred
                && e.relationship.target.project == Some(project("better-combat"))
        })
        .map(|e| RelationshipChoice::from(&e.relationship))
        .expect("inferred required edge");
    let mention_choice = baseline
        .graph()
        .edges
        .iter()
        .find(|e| e.relationship.target.project == Some(project("other")))
        .map(|e| RelationshipChoice::from(&e.relationship))
        .expect("mention edge");

    // Explicit selection + recalculation with new revision adds optional (+ transitive dep) & inferred target.
    let choices = BTreeSet::from([opt_choice.clone(), inferred_choice.clone()]);
    let rev2 = Uuid::new_v4();
    let updated = preview_with(
        &[&fixture],
        ResolveRequest {
            revision: rev2,
            observations: &observations,
            ..request(&roots)
        },
        &inputs,
        &InstallationPolicy::default(),
        &choices,
    )
    .unwrap();
    assert_ne!(updated.revision(), baseline.revision());
    assert_eq!(updated.status(), PlanStatus::FullyResolved);
    assert_eq!(updated.relationship_choices(), &choices);
    assert_eq!(updated.files().len(), 4);
    assert_eq!(
        updated.download_estimate(),
        DownloadEstimate {
            files: 4,
            known_bytes: 100 + 200 + 300 + 400,
            unknown_sizes: 0,
        }
    );
    assert!(
        updated
            .graph()
            .edges
            .iter()
            .filter(|e| e.selected_by_user)
            .count()
            == 2
    );

    // Selecting an unselectable Mention relationship produces UnresolvedRelationshipSelection.
    let bad_choices = BTreeSet::from([mention_choice]);
    let rejected = preview_with(
        &[&fixture],
        ResolveRequest {
            revision: Uuid::new_v4(),
            observations: &observations,
            ..request(&roots)
        },
        &inputs,
        &InstallationPolicy::default(),
        &bad_choices,
    )
    .unwrap();
    assert_eq!(rejected.status(), PlanStatus::PartiallyResolved);
    assert_eq!(rejected.files().len(), 1);
    assert!(
        rejected
            .compatibility()
            .findings
            .iter()
            .any(|f| f.issue.problem == Problem::UnresolvedRelationshipSelection)
    );
}

#[test]
fn unconfirmed_identity_forbids_cross_source_substitution_while_confirmed_membership_allows_it() {
    let cf_app = cf_details(10, 100, 1, vec![cf_required(100, 20)]);
    let mut cf_lib = cf_details(20, 200, 1, vec![]);
    cf_lib.files[0].download = DownloadAccess::Manual {
        official_url: "https://www.curseforge.com/minecraft/mc-mods/shared-lib".into(),
    };
    cf_lib.files[0].provenance.source_metadata.insert(
        "download_reason".into(),
        serde_json::Value::String("distribution_restricted".into()),
    );
    let mut mr_lib = details("shared-lib", "mrlib1", 1, vec![]);
    mr_lib.files[0].size_bytes = Some(2_048);

    let cf = cf_fixture([cf_app, cf_lib]);
    let mr = Fixture::new([mr_lib]);
    let inputs = merged_inputs(&[&cf, &mr]);
    let roots = [Selection {
        project: cf_project(10),
        version: cf_version(100),
        file: None,
    }];
    let allow_alt = InstallationPolicy {
        allow_source_alternatives: true,
        preferred_source: Some(Source::Modrinth),
        ..Default::default()
    };

    // Same title & slug without mutual cross-links -> CatalogMatching produces NO confirmed membership.
    let mr_unconfirmed: Project = serde_json::from_value(serde_json::json!({
        "id": {"source": "modrinth", "id": "shared-lib"},
        "title": "Shared Lib",
        "slug": "shared-lib",
        "kinds": ["mod"],
        "provenance": {"fetched_at_unix_ms": 100, "source_metadata": {}}
    }))
    .unwrap();
    let cf_unconfirmed: Project = serde_json::from_value(serde_json::json!({
        "id": {"source": "curseforge", "id": 20},
        "title": "Shared Lib",
        "slug": "shared-lib",
        "kinds": ["mod"],
        "provenance": {"fetched_at_unix_ms": 100, "official_url": "https://www.curseforge.com/minecraft/mc-mods/shared-lib", "source_metadata": {}}
    }))
    .unwrap();
    let unconfirmed_memberships =
        CatalogMatching::new(100).observe(&[mr_unconfirmed, cf_unconfirmed]);
    assert!(unconfirmed_memberships.is_empty());

    let no_sub = preview_with(
        &[&cf, &mr],
        ResolveRequest {
            memberships: &unconfirmed_memberships,
            ..request(&roots)
        },
        &inputs,
        &allow_alt,
        &BTreeSet::new(),
    )
    .unwrap();
    // Must stay on CurseForge manual route — never silently substitute Modrinth without confirmation!
    assert_eq!(no_sub.status(), PlanStatus::PartiallyResolved);
    assert_eq!(
        no_sub.graph().nodes[no_sub.files()[1].node].project,
        cf_project(20)
    );
    assert!(matches!(
        no_sub.files()[1].action,
        FileAction::Manual {
            reason: ManualReason::DistributionRestricted
        }
    ));

    // With confirmed mutual cross-links, Modrinth direct download replaces CurseForge manual route.
    let mr_confirmed: Project = serde_json::from_value(serde_json::json!({
        "id": {"source": "modrinth", "id": "shared-lib"},
        "title": "Shared Lib",
        "slug": "shared-lib",
        "kinds": ["mod"],
        "provenance": {
            "fetched_at_unix_ms": 100,
            "source_metadata": {"wiki_url": "https://www.curseforge.com/minecraft/mc-mods/shared-lib"}
        }
    }))
    .unwrap();
    let cf_confirmed: Project = serde_json::from_value(serde_json::json!({
        "id": {"source": "curseforge", "id": 20},
        "title": "Shared Lib",
        "slug": "shared-lib",
        "kinds": ["mod"],
        "provenance": {
            "fetched_at_unix_ms": 100,
            "official_url": "https://www.curseforge.com/minecraft/mc-mods/shared-lib",
            "source_metadata": {"wikiUrl": "https://modrinth.com/mod/shared-lib"}
        }
    }))
    .unwrap();
    let confirmed_memberships =
        CatalogMatching::new(100).observe(&[mr_confirmed.clone(), cf_confirmed.clone()]);
    assert_eq!(confirmed_memberships.len(), 1);

    let substituted = preview_with(
        &[&cf, &mr],
        ResolveRequest {
            memberships: &confirmed_memberships,
            ..request(&roots)
        },
        &inputs,
        &allow_alt,
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(substituted.status(), PlanStatus::FullyResolved);
    assert_eq!(
        substituted.graph().nodes[substituted.files()[1].node].project,
        project("shared-lib")
    );
    assert_eq!(substituted.files()[1].action, FileAction::Add);

    // Conflicting memberships for the same project also block substitution (AmbiguousIdentity).
    let conflicting_memberships = [
        confirmed_memberships[0].clone(),
        CatalogMatching::new(100).observe(&[mr_confirmed, cf_confirmed])[0].clone(),
    ];
    let ambiguous = preview_with(
        &[&cf, &mr],
        ResolveRequest {
            memberships: &conflicting_memberships,
            ..request(&roots)
        },
        &inputs,
        &allow_alt,
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(ambiguous.status(), PlanStatus::PartiallyResolved);
    assert_eq!(ambiguous.files().len(), 1);
    assert!(
        ambiguous
            .compatibility()
            .findings
            .iter()
            .any(|f| f.issue.problem == Problem::AmbiguousIdentity)
    );
}

#[test]
fn conflict_search_returns_verified_alternatives_or_explains_their_absence() {
    // 1) Root conflict resolved by verified ReplaceRoot alternative.
    let mut a2 = details(
        "a",
        "a2",
        2,
        vec![{
            let mut d = required("a2", "c");
            d.constraint = Some(">=2.0".into());
            d
        }],
    );
    a2.version.version_number = Some("2.0".into());
    let mut a1 = details(
        "a",
        "a1",
        1,
        vec![{
            let mut d = required("a1", "c");
            d.constraint = Some(">=1.0 <2.0".into());
            d
        }],
    );
    a1.version.version_number = Some("1.0".into());
    let mut b1 = details(
        "b",
        "b1",
        1,
        vec![{
            let mut d = required("b1", "c");
            d.constraint = Some("<2.0".into());
            d
        }],
    );
    b1.version.version_number = Some("1.0".into());
    let mut c2 = details("c", "c2", 2, vec![]);
    c2.version.version_number = Some("2.0".into());
    let mut c1 = details("c", "c1", 1, vec![]);
    c1.version.version_number = Some("1.5".into());

    let fixture = Fixture::new([a2, a1, b1, c2, c1]);
    let inputs = inputs(&fixture);
    let roots = [root("a", "a2"), root("b", "b1")];
    let plan = preview_with(
        &[&fixture],
        request(&roots),
        &inputs,
        &InstallationPolicy::default(),
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(plan.status(), PlanStatus::Blocked);
    assert!(!plan.alternatives().is_empty());
    let replace = plan
        .alternatives()
        .iter()
        .find(|alt| {
            matches!(
                &alt.change,
                AlternativeChange::ReplaceRoot { from, to }
                    if from == &root("a", "a2") && to.version == version("a1")
            )
        })
        .expect("verified ReplaceRoot alternative");
    assert_eq!(replace.files.len(), 3);
    assert!(replace.manual_downloads.is_empty());

    // 2) DuplicateModId caused by a selected optional relationship -> verified OmitRelationship.
    let dup_fixture = Fixture::new([
        details(
            "a",
            "a1",
            1,
            vec![dependency("a1", "opt", DependencyKind::Optional)],
        ),
        details("opt", "opt1", 1, vec![]),
    ]);
    let mut dup_inputs = super::compatibility::inputs(&dup_fixture);
    for records in dup_inputs.metadata.values_mut() {
        for record in records {
            record.mod_ids = Some(vec!["shared_mod_id".into()]);
        }
    }
    let dup_roots = [root("a", "a1")];
    let base_dup = preview_with(
        &[&dup_fixture],
        request(&dup_roots),
        &dup_inputs,
        &InstallationPolicy::default(),
        &BTreeSet::new(),
    )
    .unwrap();
    let opt_choice = RelationshipChoice::from(&base_dup.graph().edges[0].relationship);
    let dup_plan = preview_with(
        &[&dup_fixture],
        request(&dup_roots),
        &dup_inputs,
        &InstallationPolicy::default(),
        &BTreeSet::from([opt_choice.clone()]),
    )
    .unwrap();
    assert_eq!(dup_plan.status(), PlanStatus::Blocked);
    assert!(dup_plan.compatibility().findings.iter().any(|f| matches!(
        f.issue.problem,
        Problem::DuplicateModId {
            confirmed: true,
            ..
        }
    )));
    assert!(
        dup_plan
            .alternatives()
            .iter()
            .any(|alt| alt.change == AlternativeChange::OmitRelationship(opt_choice.clone()))
    );

    // 3) Exhaustive absence: no candidate resolves the conflict, incomplete is empty.
    let impossible = Fixture::new([
        details(
            "a",
            "a1",
            1,
            vec![dependency("a1", "b", DependencyKind::Incompatible)],
        ),
        details("b", "b1", 1, vec![]),
        details("b", "b2", 2, vec![]),
    ]);
    let imp_roots = [root("a", "a1"), root("b", "b1")];
    let imp_plan = preview_with(
        &[&impossible],
        request(&imp_roots),
        &super::compatibility::inputs(&impossible),
        &InstallationPolicy::default(),
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(imp_plan.status(), PlanStatus::Blocked);
    assert!(imp_plan.alternatives().is_empty());
    assert!(imp_plan.alternative_search().checked > 0);
    assert!(imp_plan.alternative_search().incomplete.is_empty());

    // 4) Bounded absence: more than MAX_CANDIDATES (12) failing candidates records Limit(Alternatives).
    let mut many = vec![details(
        "a",
        "a1",
        1,
        vec![dependency("a1", "b", DependencyKind::Incompatible)],
    )];
    for idx in 1..=15 {
        many.push(details("b", &format!("b{idx}"), idx, vec![]));
    }
    let many_fixture = Fixture::new(many);
    let bounded_plan = preview_with(
        &[&many_fixture],
        request(&imp_roots),
        &super::compatibility::inputs(&many_fixture),
        &InstallationPolicy::default(),
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(bounded_plan.status(), PlanStatus::Blocked);
    assert!(bounded_plan.alternatives().is_empty());
    assert!(
        bounded_plan
            .alternative_search()
            .incomplete
            .contains(&Problem::Limit(Limit::Alternatives))
    );

    // 5) Uncertain candidate: complete candidate with missing file metadata records UnknownCompatibility.
    let uncertain_fixture = Fixture::new([
        details(
            "a",
            "a1",
            1,
            vec![dependency("a1", "b", DependencyKind::Incompatible)],
        ),
        details("a", "a2", 2, vec![]),
        details("b", "b1", 1, vec![]),
    ]);
    let mut unc_inputs = super::compatibility::inputs(&uncertain_fixture);
    // Strip file metadata for a2 so replay graph is complete but Unknown compatibility!
    let a2_file = uncertain_fixture.versions[&version("a2")].files[0]
        .id
        .clone();
    unc_inputs.metadata.remove(&Subject::File(a2_file));
    let unc_plan = preview_with(
        &[&uncertain_fixture],
        request(&imp_roots),
        &unc_inputs,
        &InstallationPolicy::default(),
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(unc_plan.status(), PlanStatus::Blocked);
    assert!(unc_plan.alternatives().is_empty());
    assert!(
        unc_plan
            .alternative_search()
            .incomplete
            .contains(&Problem::UnknownCompatibility)
    );
    assert!(unc_plan.compatibility().nodes.values().flatten().all(|a| {
        a.reasons
            .iter()
            .all(|r| !(r.field == Field::GameVersion && r.code == Code::Mismatch))
    }));

    // 6) Incomplete replay uncertainty (transitive DownloadAccess::Unknown) and Limit::Requests.
    let mut dep_unknown = details("dep", "dep1", 1, vec![]);
    dep_unknown.files[0].download = DownloadAccess::Unknown;
    let replay_uncertain = Fixture::new([
        details(
            "a",
            "a1",
            1,
            vec![dependency("a1", "b", DependencyKind::Incompatible)],
        ),
        details("a", "a2", 2, vec![required("a2", "dep")]),
        details("b", "b1", 1, vec![]),
        dep_unknown,
    ]);
    let replay_plan = preview_with(
        &[&replay_uncertain],
        request(&imp_roots),
        &super::compatibility::inputs(&replay_uncertain),
        &InstallationPolicy::default(),
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(replay_plan.status(), PlanStatus::Blocked);
    assert!(replay_plan.alternatives().is_empty());
    assert!(
        replay_plan
            .alternative_search()
            .incomplete
            .contains(&Problem::DownloadAccessUnknown)
    );

    let tight_resolver = Resolver::new(
        [&impossible as &dyn ContentProvider],
        ResolveLimits {
            requests: 2,
            ..ResolveLimits::default()
        },
    )
    .unwrap();
    let tight_plan =
        tauri::async_runtime::block_on(tight_resolver.preview_installation_with_policy(
            request(&imp_roots),
            &super::compatibility::inputs(&impossible),
            &InstallationPolicy::default(),
            &BTreeSet::new(),
            CancellationToken::new(),
        ))
        .unwrap();
    assert_eq!(tight_plan.status(), PlanStatus::Blocked);
    assert!(tight_plan.alternatives().is_empty());
    assert!(
        tight_plan
            .alternative_search()
            .incomplete
            .contains(&Problem::Limit(Limit::Requests))
    );
}
