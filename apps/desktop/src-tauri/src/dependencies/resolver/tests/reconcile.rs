use std::{
    collections::BTreeSet,
    io::Write,
    sync::{Arc, atomic::Ordering},
};

use sha2::{Digest, Sha256};

use super::{compatibility::inputs, *};
use crate::{
    dependencies::{
        compatibility::Side,
        resolver::preview::{
            ActionCause, ActionConfirmation, ChannelPolicy, ConfirmationReason,
            ConfirmationRejection, ConflictReason, CoverageGapReason, DependentKind,
            DownloadEstimate, FileAction, FreshnessCheck, InstallPlan, InstallationPolicy,
            InstalledOrigin, InstalledRecord, InstalledSnapshot, PinMode, PlanStatus,
            ProposedAction, ReconciledActionKind, ReconciliationRequest, RemovalRequest,
            RemoveReason, ReplaceReason, ReverseDependencyCoverage, StaleReason, VersionOrder,
            VersionOrderUncertainty, compute_freshness_snapshot,
        },
    },
    providers::local::LocalProvider,
};

fn versioned_details(
    project_id: &str,
    version_id: &str,
    version_number: &str,
    published: u64,
    dependencies: Vec<Dependency>,
) -> VersionDetails {
    let mut row = details(project_id, version_id, published, dependencies);
    row.version.version_number = Some(version_number.into());
    row.files[0].filename = format!("{project_id}-{version_number}.jar");
    row.files[0].size_bytes = Some(2_048);
    row
}

fn dep_constraint(origin: &str, target: &str, expr: &str) -> Dependency {
    let mut dep = required(origin, target);
    dep.constraint = Some(expr.into());
    dep
}

fn installed_record(fixture: &Fixture, project_id: &str, version_id: &str) -> InstalledRecord {
    let details = &fixture.versions[&version(version_id)];
    let file = &details.files[0];
    InstalledRecord {
        key: format!("{project_id}:{version_id}"),
        selection: Some(Selection {
            project: project(project_id),
            version: version(version_id),
            file: Some(file.id.clone()),
        }),
        version_number: details.version.version_number.clone(),
        filename: file.filename.clone(),
        sha256: Some(format!("sha256-{project_id}-{version_id}")),
        in_lockfile: true,
        origin: InstalledOrigin::Managed,
        pin: PinMode::None,
        locally_modified: false,
        explicit: true,
        provenance: Provenance {
            api_version: Some("v2".into()),
            fetched_at_unix_ms: Some(10),
            official_url: Some(format!("https://modrinth.com/mod/{project_id}")),
            source_metadata: BTreeMap::new(),
        },
    }
}

fn unknown_record(key: &str, filename: &str, origin: InstalledOrigin) -> InstalledRecord {
    InstalledRecord {
        key: key.into(),
        selection: None,
        version_number: None,
        filename: filename.into(),
        sha256: Some(format!("sha256-{key}")),
        in_lockfile: false,
        origin,
        pin: PinMode::None,
        locally_modified: false,
        explicit: true,
        provenance: Provenance::default(),
    }
}

fn reconcile_with(
    providers: &[&dyn ContentProvider],
    request: ResolveRequest<'_>,
    inputs: &Inputs<'_>,
    reconciliation: &ReconciliationRequest<'_>,
    cancel: CancellationToken,
) -> Result<InstallPlan, SourceError> {
    let resolver = Resolver::new(providers.iter().copied(), ResolveLimits::default()).unwrap();
    tauri::async_runtime::block_on(resolver.preview_reconciliation(
        request,
        inputs,
        reconciliation,
        cancel,
    ))
}

#[test]
fn keeps_installed_compatible_file_unless_policy_requests_replacement() {
    let fixture = Fixture::new([
        versioned_details(
            "a",
            "a1",
            "1.0.0",
            1,
            vec![dep_constraint("a1", "lib", ">=1.0.0")],
        ),
        versioned_details("lib", "lib1", "1.0.0", 1, vec![]),
        versioned_details("lib", "lib2", "2.0.0", 2, vec![]),
    ]);
    let base_inputs = inputs(&fixture);
    let installed_sel = Selection {
        project: project("lib"),
        version: version("lib1"),
        file: Some(fixture.versions[&version("lib1")].files[0].id.clone()),
    };
    let inputs_with_installed = Inputs {
        installed: std::slice::from_ref(&installed_sel),
        ..inputs(&fixture)
    };

    // Default preview_installation uses Inputs.installed and keeps compatible Lib v1.0.0.
    let resolver =
        Resolver::new([&fixture as &dyn ContentProvider], ResolveLimits::default()).unwrap();
    let plan = tauri::async_runtime::block_on(resolver.preview_installation(
        request(&[root("a", "a1")]),
        &inputs_with_installed,
        CancellationToken::new(),
    ))
    .unwrap();
    fixture.assert_no_repeated_reads();
    assert_eq!(plan.status(), PlanStatus::FullyResolved);
    assert_eq!(
        plan.download_estimate(),
        DownloadEstimate {
            files: 1,
            known_bytes: 2_048,
            unknown_sizes: 0,
        }
    );
    let lib_action = plan
        .actions()
        .iter()
        .find(|a| {
            a.target
                .as_ref()
                .is_some_and(|s| s.project == project("lib"))
        })
        .unwrap();
    assert_eq!(lib_action.kind, ReconciledActionKind::Keep);
    assert_eq!(lib_action.target.as_ref().unwrap().version, version("lib1"));
    assert!(
        lib_action
            .causes
            .contains(&ActionCause::CompatibleInstalledPreserved)
    );
    let mod_a_action = plan
        .actions()
        .iter()
        .find(|a| a.target.as_ref().is_some_and(|s| s.project == project("a")))
        .unwrap();
    assert_eq!(mod_a_action.kind, ReconciledActionKind::Install);

    // When policy explicitly asks to replace compatible installed files, Lib upgrades to v2.0.0.
    let mut lib_rec = installed_record(&fixture, "lib", "lib1");
    lib_rec.explicit = false;
    let snapshot = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![lib_rec],
    };
    let policy = InstallationPolicy {
        replace_compatible_installed: true,
        ..Default::default()
    };
    let choices = BTreeSet::new();
    let req = ReconciliationRequest {
        policy: &policy,
        relationship_choices: &choices,
        snapshot: &snapshot,
        removals: &[],
        confirmations: &[],
    };
    let upgraded = reconcile_with(
        &[&fixture],
        request(&[root("a", "a1")]),
        &base_inputs,
        &req,
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(upgraded.status(), PlanStatus::FullyResolved);
    assert_eq!(upgraded.download_estimate().files, 2);
    let lib_upgrade = upgraded
        .actions()
        .iter()
        .find(|a| {
            a.target
                .as_ref()
                .is_some_and(|s| s.project == project("lib"))
        })
        .unwrap();
    assert_eq!(
        lib_upgrade.kind,
        ReconciledActionKind::Upgrade {
            order: VersionOrder::Upgrade
        }
    );
    assert_eq!(
        lib_upgrade.target.as_ref().unwrap().version,
        version("lib2")
    );
}

#[test]
fn upgrade_and_downgrade_use_loader_version_semantics_not_lexicographical() {
    // Fabric SemVer: "1.10.0" > "1.2.0" even though "1.10.0" < "1.2.0" lexicographically.
    let fixture = Fixture::new([
        versioned_details("a", "a_old", "1.2.0", 1, vec![]),
        versioned_details("a", "a_new", "1.10.0", 2, vec![]),
    ]);
    let base_inputs = inputs(&fixture);
    let policy = InstallationPolicy::default();
    let choices = BTreeSet::new();

    // Upgrade 1.2.0 -> 1.10.0
    let snap_old = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![installed_record(&fixture, "a", "a_old")],
    };
    let up = reconcile_with(
        &[&fixture],
        request(&[root("a", "a_new")]),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap_old,
            removals: &[],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(up.status(), PlanStatus::FullyResolved);
    assert_eq!(
        up.actions()[0].kind,
        ReconciledActionKind::Upgrade {
            order: VersionOrder::Upgrade
        }
    );
    assert_eq!(up.files()[0].action, FileAction::Upgrade);
    assert_eq!(up.download_estimate().files, 1);

    // Downgrade 1.10.0 -> 1.2.0
    let snap_new = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![installed_record(&fixture, "a", "a_new")],
    };
    let down = reconcile_with(
        &[&fixture],
        request(&[root("a", "a_old")]),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap_new,
            removals: &[],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(down.status(), PlanStatus::FullyResolved);
    assert_eq!(
        down.actions()[0].kind,
        ReconciledActionKind::Downgrade {
            order: VersionOrder::Downgrade
        }
    );
    assert_eq!(down.files()[0].action, FileAction::Downgrade);

    // Forge Maven: "1.2.0-beta1" -> "1.2.0" is Upgrade; reverse is Downgrade.
    let mut f_beta = versioned_details("f", "fb", "1.2.0-beta1", 1, vec![]);
    f_beta.version.loaders = Some(vec![Loader::Forge]);
    let mut f_rel = versioned_details("f", "fr", "1.2.0", 2, vec![]);
    f_rel.version.loaders = Some(vec![Loader::Forge]);
    let forge_fixture = Fixture::new([f_beta, f_rel]);
    let mut forge_inputs = inputs(&forge_fixture);
    for recs in forge_inputs.metadata.values_mut() {
        recs[0].loaders = Some(vec![Loader::Forge]);
    }
    let forge_snap = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![installed_record(&forge_fixture, "f", "fb")],
    };
    let forge_roots = [root("f", "fr")];
    let forge_req = ResolveRequest {
        loader: Loader::Forge,
        ..request(&forge_roots)
    };
    let forge_up = reconcile_with(
        &[&forge_fixture],
        forge_req,
        &forge_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &forge_snap,
            removals: &[],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(forge_up.status(), PlanStatus::FullyResolved);
    assert_eq!(
        forge_up.actions()[0].kind,
        ReconciledActionKind::Upgrade {
            order: VersionOrder::Upgrade
        }
    );
}

#[test]
fn ambiguous_version_order_blocks_until_explicitly_confirmed() {
    let fixture = Fixture::new([
        versioned_details("a", "a1", "custom-alpha-one", 1, vec![]),
        versioned_details("a", "a2", "custom-beta-two", 2, vec![]),
    ]);
    let base_inputs = inputs(&fixture);
    let snapshot = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![installed_record(&fixture, "a", "a1")],
    };
    let policy = InstallationPolicy::default();
    let choices = BTreeSet::new();
    let rev = Uuid::new_v4();
    let req_roots = [root("a", "a2")];
    let req = ResolveRequest {
        revision: rev,
        ..request(&req_roots)
    };

    let blocked = reconcile_with(
        &[&fixture],
        req.clone(),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snapshot,
            removals: &[],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(blocked.status(), PlanStatus::Blocked);
    assert_eq!(blocked.download_estimate().files, 0);
    let action = &blocked.actions()[0];
    assert_eq!(
        action.kind,
        ReconciledActionKind::RequiresConfirmation {
            proposed: ProposedAction::Replace {
                reason: ReplaceReason::IndeterminateOrder,
                order: VersionOrder::Indeterminate(VersionOrderUncertainty::UnsupportedFormat),
            }
        }
    );
    let requirement = action.confirmation.as_ref().unwrap();
    assert_eq!(
        requirement.reasons,
        vec![ConfirmationReason::IndeterminateVersionOrder]
    );

    // Explicit confirmation unblocks the replacement, keeping Indeterminate order explicit.
    let confirmed = reconcile_with(
        &[&fixture],
        req,
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snapshot,
            removals: &[],
            confirmations: &[requirement.token.confirm()],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(confirmed.status(), PlanStatus::PartiallyResolved);
    assert_eq!(confirmed.download_estimate().files, 1);
    assert_eq!(
        confirmed.actions()[0].kind,
        ReconciledActionKind::Replace {
            reason: ReplaceReason::IndeterminateOrder,
            order: VersionOrder::Indeterminate(VersionOrderUncertainty::UnsupportedFormat),
        }
    );
    assert!(confirmed.actions()[0].confirmed);
}

#[test]
fn installed_file_conflict_with_new_dependency_resolves_or_reports_conflict() {
    // Resolvable: installed unprotected Lib v1.0.0 conflicts with new Mod A requiring >=2.0.0.
    let fixture = Fixture::new([
        versioned_details(
            "a",
            "a1",
            "1.0.0",
            1,
            vec![dep_constraint("a1", "lib", ">=2.0.0")],
        ),
        versioned_details(
            "b",
            "b1",
            "1.0.0",
            1,
            vec![dep_constraint("b1", "lib", "=1.0.0")],
        ),
        versioned_details("lib", "lib1", "1.0.0", 1, vec![]),
        versioned_details("lib", "lib2", "2.0.0", 2, vec![]),
    ]);
    let base_inputs = inputs(&fixture);
    let policy = InstallationPolicy::default();
    let choices = BTreeSet::new();

    let snap_only_lib = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![installed_record(&fixture, "lib", "lib1")],
    };
    let resolved = reconcile_with(
        &[&fixture],
        request(&[root("a", "a1")]),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap_only_lib,
            removals: &[],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(resolved.status(), PlanStatus::FullyResolved);
    let lib_action = resolved
        .actions()
        .iter()
        .find(|a| {
            a.target
                .as_ref()
                .is_some_and(|s| s.project == project("lib"))
        })
        .unwrap();
    assert_eq!(
        lib_action.kind,
        ReconciledActionKind::Upgrade {
            order: VersionOrder::Upgrade
        }
    );
    assert!(
        lib_action
            .causes
            .contains(&ActionCause::ConflictingDependencyReplacement)
    );

    // Unresolvable: installed Mod B requires Lib =1.0.0 while new Mod A requires Lib >=2.0.0.
    let snap_with_b = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![
            installed_record(&fixture, "b", "b1"),
            installed_record(&fixture, "lib", "lib1"),
        ],
    };
    let conflict = reconcile_with(
        &[&fixture],
        request(&[root("a", "a1")]),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap_with_b,
            removals: &[],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(conflict.status(), PlanStatus::Blocked);
    assert!(!conflict.compatibility().findings.is_empty());
}

#[test]
fn pinned_version_and_pinned_file_block_changes_until_confirmed() {
    let mut a1 = versioned_details("a", "a1", "1.0.0", 1, vec![]);
    let mut alt_file = jar(&version("a1"), "a-1.0.0-alt.jar");
    alt_file.primary = Some(false);
    alt_file.size_bytes = Some(2_048);
    a1.files.push(alt_file.clone());
    let fixture = Fixture::new([
        a1,
        versioned_details("a", "a2", "2.0.0", 2, vec![]),
        versioned_details(
            "consumer",
            "c1",
            "1.0.0",
            1,
            vec![dep_constraint("c1", "a", ">=2.0.0")],
        ),
    ]);
    let base_inputs = inputs(&fixture);
    let policy = InstallationPolicy::default();
    let choices = BTreeSet::new();
    let rev = Uuid::new_v4();

    // 1. Pinned version blocked when new dependency requires >=2.0.0.
    let mut pinned_ver = installed_record(&fixture, "a", "a1");
    pinned_ver.pin = PinMode::Version;
    let snap_ver = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![pinned_ver],
    };
    let dep_roots = [root("consumer", "c1")];
    let req_dep = ResolveRequest {
        revision: rev,
        ..request(&dep_roots)
    };
    let blocked_ver = reconcile_with(
        &[&fixture],
        req_dep.clone(),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap_ver,
            removals: &[],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(blocked_ver.status(), PlanStatus::Blocked);
    let req_list = blocked_ver.confirmation_requirements();
    assert_eq!(req_list.len(), 1);
    assert!(
        req_list[0]
            .reasons
            .contains(&ConfirmationReason::PinnedVersion)
    );

    // Confirming the exact token unlocks the upgrade.
    let confirmed_ver = reconcile_with(
        &[&fixture],
        req_dep,
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap_ver,
            removals: &[],
            confirmations: &[req_list[0].token.confirm()],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(confirmed_ver.status(), PlanStatus::FullyResolved);
    let upgraded = confirmed_ver
        .actions()
        .iter()
        .find(|a| a.target.as_ref().is_some_and(|s| s.project == project("a")))
        .unwrap();
    assert_eq!(
        upgraded.kind,
        ReconciledActionKind::Upgrade {
            order: VersionOrder::Upgrade
        }
    );
    assert!(upgraded.confirmed);

    // 2. Pinned exact file blocks even swapping to another file of the SAME version.
    let mut pinned_file = installed_record(&fixture, "a", "a1");
    pinned_file.pin = PinMode::File;
    let snap_file = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![pinned_file],
    };
    let swap_root = Selection {
        project: project("a"),
        version: version("a1"),
        file: Some(alt_file.id.clone()),
    };
    let req_swap = ResolveRequest {
        revision: rev,
        ..request(std::slice::from_ref(&swap_root))
    };
    let blocked_file = reconcile_with(
        &[&fixture],
        req_swap.clone(),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap_file,
            removals: &[],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(blocked_file.status(), PlanStatus::Blocked);
    let file_reqs = blocked_file.confirmation_requirements();
    assert_eq!(file_reqs.len(), 1);
    assert!(
        file_reqs[0]
            .reasons
            .contains(&ConfirmationReason::PinnedFile)
    );

    let confirmed_file = reconcile_with(
        &[&fixture],
        req_swap,
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap_file,
            removals: &[],
            confirmations: &[file_reqs[0].token.confirm()],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(confirmed_file.status(), PlanStatus::FullyResolved);
    assert_eq!(
        confirmed_file.actions()[0].kind,
        ReconciledActionKind::Replace {
            reason: ReplaceReason::FileChanged,
            order: VersionOrder::Same,
        }
    );
    assert!(confirmed_file.actions()[0].confirmed);
}

#[test]
fn manual_untracked_unknown_and_locally_modified_files_are_protected() {
    let fixture = Fixture::new([
        versioned_details("a", "a1", "1.0.0", 1, vec![]),
        versioned_details("b", "b1", "1.0.0", 1, vec![]),
        versioned_details("b", "b2", "2.0.0", 2, vec![]),
    ]);
    let base_inputs = inputs(&fixture);
    let mut edited = installed_record(&fixture, "b", "b1");
    edited.locally_modified = true;
    let manual_untracked = unknown_record(
        "manual-custom",
        "custom-tweaks.jar",
        InstalledOrigin::Manual,
    );
    let unknown_file = unknown_record("unknown-jar", "mystery.jar", InstalledOrigin::Unknown);

    let snapshot = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![edited, manual_untracked, unknown_file],
    };
    let policy = InstallationPolicy::default();
    let choices = BTreeSet::new();

    // Installing Mod A preserves all 3 protected files without removing or replacing them.
    let plan = reconcile_with(
        &[&fixture],
        request(&[root("a", "a1")]),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snapshot,
            removals: &[],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(plan.status(), PlanStatus::FullyResolved);
    for key in ["b:b1", "manual-custom", "unknown-jar"] {
        let kept = plan
            .actions()
            .iter()
            .find(|a| a.installed.as_ref().is_some_and(|i| i.key == key))
            .unwrap();
        assert_eq!(kept.kind, ReconciledActionKind::Keep);
        assert!(
            kept.causes
                .contains(&ActionCause::ProtectedInstalledPreserved)
        );
    }

    // Explicitly removing manual untracked file requires confirmation for ManualFile + UntrackedFile.
    let remove_manual = reconcile_with(
        &[&fixture],
        request(&[]),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snapshot,
            removals: &[RemovalRequest::ByKey("manual-custom".into())],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(remove_manual.status(), PlanStatus::Blocked);
    let req = remove_manual.confirmation_requirements();
    assert_eq!(req.len(), 1);
    assert!(req[0].reasons.contains(&ConfirmationReason::ManualFile));
    assert!(req[0].reasons.contains(&ConfirmationReason::UntrackedFile));

    // Upgrading locally modified file requires LocallyModified confirmation.
    let upgrade_edited = reconcile_with(
        &[&fixture],
        request(&[root("b", "b2")]),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snapshot,
            removals: &[],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(upgrade_edited.status(), PlanStatus::Blocked);
    let req = upgrade_edited.confirmation_requirements();
    assert_eq!(req.len(), 1);
    assert!(
        req[0]
            .reasons
            .contains(&ConfirmationReason::LocallyModified)
    );
}

#[test]
fn never_substitutes_different_project_without_confirmed_matching_identity() {
    let modrinth = Fixture::new([versioned_details("lib", "lib1", "1.0.0", 1, vec![])]);
    let mut cf_v = versioned_details("unused", "unused", "2.0.0", 2, vec![]);
    let cf_proj = ProjectId(SourceId::Curseforge(123.try_into().unwrap()));
    let cf_ver = VersionId(SourceId::Curseforge(456.try_into().unwrap()));
    cf_v.version.project = cf_proj.clone();
    cf_v.version.id = cf_ver.clone();
    cf_v.files[0].id = FileId {
        version: cf_ver.clone(),
        external_file: key("cf-lib-2.0.0.jar"),
    };
    let mut cf = Fixture::new([cf_v]);
    cf.source = Source::Curseforge;

    let mut combined = inputs(&modrinth);
    combined.metadata.extend(inputs(&cf).metadata);

    let snapshot = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![installed_record(&modrinth, "lib", "lib1")],
    };
    let policy = InstallationPolicy::default();
    let choices = BTreeSet::new();
    let cf_root = Selection {
        project: cf_proj.clone(),
        version: cf_ver,
        file: None,
    };

    // Without confirmed Matching Engine membership, CurseForge root does NOT replace Modrinth lib!
    let without_match = reconcile_with(
        &[&modrinth, &cf],
        request(std::slice::from_ref(&cf_root)),
        &combined,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snapshot,
            removals: &[],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert!(without_match.actions().iter().any(|a| {
        a.kind == ReconciledActionKind::Keep
            && a.installed.as_ref().is_some_and(|i| i.key == "lib:lib1")
    }));
    assert!(without_match.actions().iter().any(|a| {
        a.kind == ReconciledActionKind::Install
            && a.target.as_ref().is_some_and(|s| s.project == cf_proj)
    }));

    // With confirmed Matching Engine membership, switching sources requires explicit SourceSwitch confirmation.
    let m_proj: Project = serde_json::from_value(serde_json::json!({
        "id":{"source":"modrinth","id":"lib"}, "title":"Shared Lib","slug":"shared-lib","kinds":["mod"],
        "provenance":{"fetched_at_unix_ms":100,"source_metadata":{"wiki_url":"https://curseforge.com/minecraft/mc-mods/shared-lib"}}
    })).unwrap();
    let c_proj: Project = serde_json::from_value(serde_json::json!({
        "id":{"source":"curseforge","id":123}, "title":"Shared Lib","slug":"shared-lib","kinds":["mod"],
        "provenance":{"fetched_at_unix_ms":100,"official_url":"https://www.curseforge.com/minecraft/mc-mods/shared-lib/","source_metadata":{"wikiUrl":"https://modrinth.com/mod/shared-lib"}}
    })).unwrap();
    let memberships = CatalogMatching::new(100).observe(&[m_proj, c_proj]);
    assert_eq!(memberships.len(), 1);
    let with_match = reconcile_with(
        &[&modrinth, &cf],
        ResolveRequest {
            memberships: &memberships,
            ..request(std::slice::from_ref(&cf_root))
        },
        &combined,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snapshot,
            removals: &[],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(with_match.status(), PlanStatus::Blocked);
    let reqs = with_match.confirmation_requirements();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].reasons.contains(&ConfirmationReason::SourceSwitch));
}

#[test]
fn shared_library_and_transitive_reverse_dependencies_and_orphan_suggestions() {
    let fixture = Fixture::new([
        versioned_details("app", "app1", "1.0.0", 1, vec![required("app1", "mid")]),
        versioned_details("mid", "mid1", "1.0.0", 1, vec![required("mid1", "core")]),
        versioned_details("peer", "peer1", "1.0.0", 1, vec![required("peer1", "core")]),
        versioned_details("core", "core1", "1.0.0", 1, vec![]),
        versioned_details(
            "core",
            "core2",
            "2.0.0",
            2,
            vec![dependency("core2", "peer", DependencyKind::Incompatible)],
        ),
    ]);
    let base_inputs = inputs(&fixture);
    let policy = InstallationPolicy::default();
    let choices = BTreeSet::new();

    let mut core_rec = installed_record(&fixture, "core", "core1");
    core_rec.explicit = false;
    let mut mid_rec = installed_record(&fixture, "mid", "mid1");
    mid_rec.explicit = false;
    let snapshot = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![
            installed_record(&fixture, "app", "app1"),
            mid_rec.clone(),
            installed_record(&fixture, "peer", "peer1"),
            core_rec.clone(),
        ],
    };

    // 1. Removing `core` while `app -> mid -> core` and `peer -> core` remain is BLOCKED with direct & transitive chains.
    let remove_core = reconcile_with(
        &[&fixture],
        request(&[]),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snapshot,
            removals: &[RemovalRequest::ByKey("core:core1".into())],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(remove_core.status(), PlanStatus::Blocked);
    let core_action = remove_core
        .actions()
        .iter()
        .find(|a| a.installed.as_ref().is_some_and(|i| i.key == "core:core1"))
        .unwrap();
    assert_eq!(
        core_action.kind,
        ReconciledActionKind::Conflict {
            reasons: vec![ConflictReason::RequiredByInstalledDependents]
        }
    );
    let impact = core_action.reverse_impact.as_ref().unwrap();
    assert_eq!(impact.coverage, ReverseDependencyCoverage::Complete);
    assert!(impact.dependents.iter().any(|d| {
        d.installed_key == "mid:mid1"
            && d.kind == DependentKind::DirectRequired
            && d.chain.len() == 2
    }));
    assert!(impact.dependents.iter().any(|d| {
        d.installed_key == "peer:peer1"
            && d.kind == DependentKind::DirectRequired
            && d.chain.len() == 2
    }));
    assert!(impact.dependents.iter().any(|d| {
        d.installed_key == "app:app1"
            && d.kind == DependentKind::TransitiveRequired
            && d.chain.len() == 3
    }));

    // 2. Removing only `peer` keeps shared `core` without suggesting it as an orphan (still needed by app->mid).
    let remove_peer = reconcile_with(
        &[&fixture],
        request(&[]),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snapshot,
            removals: &[RemovalRequest::ByKey("peer:peer1".into())],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(remove_peer.status(), PlanStatus::FullyResolved);
    assert!(remove_peer.orphan_suggestions().is_empty());
    let peer_action = remove_peer
        .actions()
        .iter()
        .find(|a| a.installed.as_ref().is_some_and(|i| i.key == "peer:peer1"))
        .unwrap();
    assert_eq!(
        peer_action.kind,
        ReconciledActionKind::Remove {
            reason: RemoveReason::UserRequested
        }
    );
    assert!(
        peer_action
            .reverse_impact
            .as_ref()
            .unwrap()
            .confirmed_no_dependents()
    );

    // 3. Removing `app` AND `peer` leaves `mid` and `core` as orphan suggestions (kept, NOT auto-deleted!).
    let remove_roots = reconcile_with(
        &[&fixture],
        request(&[]),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snapshot,
            removals: &[
                RemovalRequest::ByKey("app:app1".into()),
                RemovalRequest::ByKey("peer:peer1".into()),
            ],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(remove_roots.status(), PlanStatus::FullyResolved);
    assert!(remove_roots.actions().iter().any(|a| {
        a.kind == ReconciledActionKind::Keep
            && a.installed.as_ref().is_some_and(|i| i.key == "core:core1")
    }));
    assert!(
        remove_roots
            .orphan_suggestions()
            .iter()
            .any(|o| o.installed.key == "mid:mid1")
    );

    // 4. Upgrading `core` to `core2` (which declares Incompatible with installed `peer`) is BLOCKED!
    let incompatible_upgrade = reconcile_with(
        &[&fixture],
        request(&[root("core", "core2")]),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snapshot,
            removals: &[],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(incompatible_upgrade.status(), PlanStatus::Blocked);
    let core_conflict = incompatible_upgrade
        .actions()
        .iter()
        .find(|a| a.installed.as_ref().is_some_and(|i| i.key == "core:core1"))
        .unwrap();
    assert!(
        core_conflict
            .reverse_impact
            .as_ref()
            .unwrap()
            .dependents
            .iter()
            .any(|d| d.installed_key == "peer:peer1"
                && d.kind == DependentKind::ExplicitIncompatibility)
    );
}

#[test]
fn incomplete_reverse_dependencies_never_mark_destructive_change_safe() {
    let fixture = Fixture::new([
        versioned_details("a", "a1", "1.0.0", 1, vec![]),
        versioned_details("b", "b1", "1.0.0", 1, vec![]),
    ]);
    let base_inputs = inputs(&fixture);
    let policy = InstallationPolicy::default();
    let choices = BTreeSet::new();
    let rev = Uuid::new_v4();
    let snapshot = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![
            installed_record(&fixture, "a", "a1"),
            installed_record(&fixture, "b", "b1"),
            unknown_record("mystery", "mystery.jar", InstalledOrigin::Unknown),
        ],
    };

    // Removing `a` when `mystery.jar` has unknown origin -> Partial coverage, blocks without confirmation.
    let req = ResolveRequest {
        revision: rev,
        ..request(&[])
    };
    let blocked = reconcile_with(
        &[&fixture],
        req.clone(),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snapshot,
            removals: &[RemovalRequest::ByKey("a:a1".into())],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(blocked.status(), PlanStatus::Blocked);
    assert_eq!(
        blocked.reverse_coverage(),
        ReverseDependencyCoverage::Partial
    );
    let a_action = blocked
        .actions()
        .iter()
        .find(|a| a.installed.as_ref().is_some_and(|i| i.key == "a:a1"))
        .unwrap();
    let impact = a_action.reverse_impact.as_ref().unwrap();
    assert_eq!(impact.coverage, ReverseDependencyCoverage::Partial);
    assert!(!impact.confirmed_no_dependents());
    assert!(
        impact.coverage_gaps.iter().any(|g| {
            g.installed_key == "mystery" && g.reason == CoverageGapReason::UnknownOrigin
        })
    );
    let confirmation = a_action.confirmation.as_ref().unwrap();
    assert_eq!(
        confirmation.reasons,
        vec![ConfirmationReason::IncompleteReverseDependencies]
    );

    // Even after explicit confirmation, status is PartiallyResolved (NEVER FullyResolved!).
    let confirmed = reconcile_with(
        &[&fixture],
        req,
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snapshot,
            removals: &[RemovalRequest::ByKey("a:a1".into())],
            confirmations: &[confirmation.token.confirm()],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(confirmed.status(), PlanStatus::PartiallyResolved);
    assert_eq!(
        confirmed.reverse_coverage(),
        ReverseDependencyCoverage::Partial
    );
    let a_removed = confirmed
        .actions()
        .iter()
        .find(|a| a.installed.as_ref().is_some_and(|i| i.key == "a:a1"))
        .unwrap();
    assert_eq!(
        a_removed.kind,
        ReconciledActionKind::Remove {
            reason: RemoveReason::UserRequested
        }
    );
    assert!(a_removed.confirmed);
}

#[test]
fn freshness_and_confirmations_reject_stale_revision_snapshot_and_mismatched_action() {
    let fixture = Fixture::new([
        versioned_details("a", "a1", "1.0.0", 1, vec![]),
        versioned_details("a", "a2", "2.0.0", 2, vec![]),
        versioned_details("a", "a3", "3.0.0", 3, vec![]),
        versioned_details("b", "b1", "1.0.0", 1, vec![]),
        versioned_details("b", "b2", "2.0.0", 2, vec![]),
    ]);
    let base_inputs = inputs(&fixture);
    let policy = InstallationPolicy::default();
    let choices = BTreeSet::new();
    let rev1 = Uuid::new_v4();
    let prof_rev1 = Uuid::new_v4();

    let mut a_pinned = installed_record(&fixture, "a", "a1");
    a_pinned.pin = PinMode::Version;
    let mut b_pinned = installed_record(&fixture, "b", "b1");
    b_pinned.pin = PinMode::Version;
    let snapshot = InstalledSnapshot {
        profile_revision: prof_rev1,
        entries: vec![a_pinned, b_pinned],
    };

    let roots_a2 = [root("a", "a2")];
    let req1 = ResolveRequest {
        revision: rev1,
        ..request(&roots_a2)
    };
    let recon1 = ReconciliationRequest {
        policy: &policy,
        relationship_choices: &choices,
        snapshot: &snapshot,
        removals: &[],
        confirmations: &[],
    };
    let initial = reconcile_with(
        &[&fixture],
        req1.clone(),
        &base_inputs,
        &recon1,
        CancellationToken::new(),
    )
    .unwrap();
    let token_a2 = initial.confirmation_requirements()[0].token.clone();

    // Freshness check passes on identical snapshot, fails when executable check sees missing confirmation.
    let current_fp = compute_freshness_snapshot(&req1, &base_inputs, &recon1).unwrap();
    assert_eq!(initial.verify_freshness(&current_fp), FreshnessCheck::Fresh);
    assert!(matches!(
        initial.verify_executable(&current_fp),
        FreshnessCheck::Stale(reasons) if reasons.contains(&StaleReason::MissingConfirmations { count: 1 })
    ));

    // Confirming at exact same revision & snapshot succeeds and passes verify_executable.
    let confirmed_plan = reconcile_with(
        &[&fixture],
        req1.clone(),
        &base_inputs,
        &ReconciliationRequest {
            confirmations: &[token_a2.confirm()],
            ..recon1.clone()
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(confirmed_plan.status(), PlanStatus::FullyResolved);
    assert_eq!(
        confirmed_plan.verify_executable(&current_fp),
        FreshnessCheck::Fresh
    );

    // Changing profile_revision makes old plan stale and rejects old confirmation as StaleRevision.
    let mut snapshot_rev2 = snapshot.clone();
    snapshot_rev2.profile_revision = Uuid::new_v4();
    let recon_rev2 = ReconciliationRequest {
        snapshot: &snapshot_rev2,
        confirmations: &[token_a2.confirm()],
        ..recon1.clone()
    };
    let fp_rev2 = compute_freshness_snapshot(&req1, &base_inputs, &recon_rev2).unwrap();
    assert!(matches!(
        confirmed_plan.verify_freshness(&fp_rev2),
        FreshnessCheck::Stale(reasons) if reasons.iter().any(|r| matches!(r, StaleReason::ProfileRevisionMismatch { .. }))
    ));
    let stale_rev_plan = reconcile_with(
        &[&fixture],
        req1.clone(),
        &base_inputs,
        &recon_rev2,
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(stale_rev_plan.status(), PlanStatus::Blocked);
    assert_eq!(stale_rev_plan.rejected_confirmations().len(), 1);
    assert_eq!(
        stale_rev_plan.rejected_confirmations()[0].reason,
        ConfirmationRejection::StaleRevision
    );

    // Mutating significant inputs (e.g. channel policy) WITHOUT bumping revision rejects as StaleSnapshot!
    let mutated_policy = InstallationPolicy {
        channels: ChannelPolicy::IncludeBeta,
        ..Default::default()
    };
    let stale_snap_plan = reconcile_with(
        &[&fixture],
        req1.clone(),
        &base_inputs,
        &ReconciliationRequest {
            policy: &mutated_policy,
            confirmations: &[token_a2.confirm()],
            ..recon1.clone()
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(stale_snap_plan.status(), PlanStatus::Blocked);
    assert_eq!(
        stale_snap_plan.rejected_confirmations()[0].reason,
        ConfirmationRejection::StaleSnapshot
    );

    // Reusing token for a DIFFERENT target version (a3) or DIFFERENT file (b2) or DIFFERENT action (Remove a) is rejected!
    let other_version = reconcile_with(
        &[&fixture],
        ResolveRequest {
            revision: rev1,
            ..request(&[root("a", "a3")])
        },
        &base_inputs,
        &ReconciliationRequest {
            confirmations: &[token_a2.confirm()],
            ..recon1.clone()
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(other_version.status(), PlanStatus::Blocked);
    assert!(!other_version.rejected_confirmations().is_empty());

    // Even with a freshly matching snapshot fingerprint, forging/swapping an action_fingerprint for another action fails with ActionMismatch!
    let roots_b2 = [root("b", "b2")];
    let req_b = ResolveRequest {
        revision: rev1,
        ..request(&roots_b2)
    };
    let fp_b = compute_freshness_snapshot(&req_b, &base_inputs, &recon1).unwrap();
    let swapped_action_token = ActionConfirmation {
        token: crate::dependencies::resolver::preview::ConfirmationToken {
            revision: rev1,
            profile_revision: prof_rev1,
            snapshot_fingerprint: fp_b.snapshot_fingerprint,
            action_fingerprint: token_a2.action_fingerprint.clone(),
        },
    };
    let mismatch_plan = reconcile_with(
        &[&fixture],
        req_b,
        &base_inputs,
        &ReconciliationRequest {
            confirmations: &[swapped_action_token],
            ..recon1
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(mismatch_plan.status(), PlanStatus::Blocked);
    assert_eq!(
        mismatch_plan.rejected_confirmations()[0].reason,
        ConfirmationRejection::ActionMismatch
    );
}

#[test]
fn reconciliation_is_deterministic_and_supports_cancellation() {
    let fixture = Fixture::new([
        versioned_details("a", "a1", "1.0.0", 1, vec![]),
        versioned_details("b", "b1", "1.0.0", 1, vec![]),
        versioned_details("c", "c1", "1.0.0", 1, vec![]),
        versioned_details("c", "c2", "2.0.0", 2, vec![]),
    ]);
    let base_inputs = inputs(&fixture);
    let policy = InstallationPolicy::default();
    let choices = BTreeSet::new();
    let rev = Uuid::new_v4();
    let prof_rev = Uuid::new_v4();

    let rec_a = installed_record(&fixture, "a", "a1");
    let rec_c = installed_record(&fixture, "c", "c1");
    let rec_u = unknown_record("zzz-local", "local.jar", InstalledOrigin::Manual);

    let snap_1 = InstalledSnapshot {
        profile_revision: prof_rev,
        entries: vec![rec_a.clone(), rec_c.clone(), rec_u.clone()],
    };
    let snap_2 = InstalledSnapshot {
        profile_revision: prof_rev,
        entries: vec![rec_u, rec_c, rec_a],
    };
    let roots_1 = [root("b", "b1"), root("c", "c2")];
    let roots_2 = [root("c", "c2"), root("b", "b1")];
    let rem_1 = [RemovalRequest::ByKey("a:a1".into())];

    let plan_1 = reconcile_with(
        &[&fixture],
        ResolveRequest {
            revision: rev,
            ..request(&roots_1)
        },
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap_1,
            removals: &rem_1,
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    let plan_2 = reconcile_with(
        &[&fixture],
        ResolveRequest {
            revision: rev,
            ..request(&roots_2)
        },
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap_2,
            removals: &rem_1,
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(plan_1, plan_2);
    assert_eq!(plan_1.freshness(), plan_2.freshness());

    // Pre-cancelled token performs zero reads and publishes no plan.
    let cancel = CancellationToken::new();
    cancel.cancel();
    let cancelled_fixture = Fixture::new([versioned_details("a", "a1", "1.0.0", 1, vec![])]);
    assert_eq!(
        reconcile_with(
            &[&cancelled_fixture],
            request(&[root("a", "a1")]),
            &inputs(&cancelled_fixture),
            &ReconciliationRequest {
                policy: &policy,
                relationship_choices: &choices,
                snapshot: &InstalledSnapshot::default(),
                removals: &[],
                confirmations: &[],
            },
            cancel,
        ),
        Err(SourceError::Cancelled)
    );
    assert!(cancelled_fixture.detail_reads.lock().unwrap().is_empty());

    // In-flight cancellation aborts cleanly.
    tauri::async_runtime::block_on(async {
        let mut slow = Fixture::new([
            versioned_details("a", "a1", "1.0.0", 1, vec![]),
            versioned_details("b", "b1", "1.0.0", 1, vec![]),
        ]);
        slow.delay = Duration::from_millis(80);
        let slow = Arc::new(slow);
        let snap = InstalledSnapshot {
            profile_revision: Uuid::new_v4(),
            entries: vec![installed_record(&slow, "a", "a1")],
        };
        let resolver = Resolver::new(
            [slow.as_ref() as &dyn ContentProvider],
            ResolveLimits::default(),
        )
        .unwrap();
        let token = CancellationToken::new();
        let trigger = token.clone();
        let watching = slow.clone();
        tokio::spawn(async move {
            while watching.in_flight.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
            trigger.cancel();
        });
        let result = resolver
            .preview_reconciliation(
                request(&[root("b", "b1")]),
                &inputs(&slow),
                &ReconciliationRequest {
                    policy: &policy,
                    relationship_choices: &choices,
                    snapshot: &snap,
                    removals: &[],
                    confirmations: &[],
                },
                token,
            )
            .await;
        assert_eq!(result, Err(SourceError::Cancelled));
        assert_eq!(slow.in_flight.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn preview_reconciliation_does_not_mutate_filesystem_or_lockfile() {
    let dir = tempfile::tempdir().unwrap();
    let mod_path = dir.path().join("local-mod.jar");
    {
        let file = std::fs::File::create(&mod_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(
            br#"{"schemaVersion":1,"id":"localmod","version":"1.0.0","environment":"*","depends":{"fabricloader":">=0.15.0","minecraft":"1.20.1"}}"#,
        )
        .unwrap();
        zip.finish().unwrap();
    }
    let lockfile_path = dir.path().join("modhub.lock.json");
    let lockfile_bytes =
        br#"{"revision":"00000000-0000-0000-0000-000000000001","files":["local-mod.jar"]}"#;
    std::fs::write(&lockfile_path, lockfile_bytes).unwrap();

    let snapshot_dir = |path: &std::path::Path| -> BTreeMap<String, Vec<u8>> {
        let mut map = BTreeMap::new();
        for entry in std::fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            let digest = Sha256::digest(std::fs::read(entry.path()).unwrap()).to_vec();
            map.insert(name, digest);
        }
        map
    };
    let before = snapshot_dir(dir.path());

    let cap_dir =
        cap_std::fs::Dir::open_ambient_dir(dir.path(), cap_std::ambient_authority()).unwrap();
    let local_provider = tauri::async_runtime::block_on(LocalProvider::index(
        cap_dir,
        vec![std::path::PathBuf::from("local-mod.jar")],
        CancellationToken::new(),
    ))
    .unwrap();
    let scanned = tauri::async_runtime::block_on(local_provider.search(
        SearchRequest {
            query: None,
            kind: None,
            categories: None,
            game_version: None,
            loader: None,
            license: None,
            environment: None,
            release_channel: None,
            sort: Sort::Relevance,
            locale: None,
            page: PageRequest::Offset {
                offset: 0,
                limit: std::num::NonZeroU32::new(10).unwrap(),
            },
        },
        CancellationToken::new(),
    ))
    .unwrap();
    let local_project = scanned.items[0].id.clone();
    let local_versions = tauri::async_runtime::block_on(local_provider.versions(
        local_project.clone(),
        PageRequest::Unpaged,
        CancellationToken::new(),
    ))
    .unwrap();
    let local_ver = local_versions.items[0].id.clone();
    let local_files = tauri::async_runtime::block_on(
        local_provider.files(local_ver.clone(), CancellationToken::new()),
    )
    .unwrap();
    let local_file = local_files[0].id.clone();

    let remote = Fixture::new([versioned_details("remote", "r1", "1.0.0", 1, vec![])]);
    let mut combined_inputs = inputs(&remote);
    combined_inputs.side = Some(Side::Client);
    let snap = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![InstalledRecord {
            key: "local-mod.jar".into(),
            selection: Some(Selection {
                project: local_project,
                version: local_ver,
                file: Some(local_file),
            }),
            version_number: Some("1.0.0".into()),
            filename: "local-mod.jar".into(),
            sha256: None,
            in_lockfile: true,
            origin: InstalledOrigin::Manual,
            pin: PinMode::File,
            locally_modified: false,
            explicit: true,
            provenance: Provenance::default(),
        }],
    };
    let policy = InstallationPolicy::default();
    let choices = BTreeSet::new();

    // Run both an install preview and a removal preview — neither touches disk!
    let _ = reconcile_with(
        &[&local_provider, &remote],
        request(&[root("remote", "r1")]),
        &combined_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap,
            removals: &[],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    let _ = reconcile_with(
        &[&local_provider, &remote],
        request(&[]),
        &combined_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap,
            removals: &[RemovalRequest::ByKey("local-mod.jar".into())],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();

    let after = snapshot_dir(dir.path());
    assert_eq!(before, after);
}

#[test]
fn multi_removal_fixed_point_prevents_contradictory_actions_and_coverage_overstatement() {
    let fixture = Fixture::new([
        versioned_details("top", "top1", "1.0.0", 1, vec![required("top1", "app")]),
        versioned_details("app", "app1", "1.0.0", 1, vec![required("app1", "lib")]),
        versioned_details("lib", "lib1", "1.0.0", 1, vec![]),
        versioned_details("solo", "solo1", "1.0.0", 1, vec![]),
    ]);
    let base_inputs = inputs(&fixture);
    let policy = InstallationPolicy::default();
    let choices = BTreeSet::new();

    // Scenario A: pinned `app -> lib`, removing both without confirming `app`:
    // `app` stays RequiresConfirmation, `lib` must become Conflict (NEVER Remove + Install!).
    let mut pinned_app = installed_record(&fixture, "app", "app1");
    pinned_app.pin = PinMode::File;
    let snap_a = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![pinned_app, installed_record(&fixture, "lib", "lib1")],
    };
    let plan_a = reconcile_with(
        &[&fixture],
        request(&[]),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap_a,
            removals: &[
                RemovalRequest::ByKey("app:app1".into()),
                RemovalRequest::ByKey("lib:lib1".into()),
            ],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(plan_a.status(), PlanStatus::Blocked);
    assert_eq!(plan_a.download_estimate().files, 0);
    let lib_actions: Vec<_> = plan_a
        .actions()
        .iter()
        .filter(|a| a.installed.as_ref().is_some_and(|i| i.key == "lib:lib1"))
        .collect();
    assert_eq!(lib_actions.len(), 1);
    assert_eq!(
        lib_actions[0].kind,
        ReconciledActionKind::Conflict {
            reasons: vec![ConflictReason::RequiredByInstalledDependents]
        }
    );

    // Scenario B: `top -> app -> lib`, removing `[app, lib]` -> BOTH must be Conflict!
    let snap_b = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![
            installed_record(&fixture, "top", "top1"),
            installed_record(&fixture, "app", "app1"),
            installed_record(&fixture, "lib", "lib1"),
        ],
    };
    let plan_b = reconcile_with(
        &[&fixture],
        request(&[]),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap_b,
            removals: &[
                RemovalRequest::ByKey("app:app1".into()),
                RemovalRequest::ByKey("lib:lib1".into()),
            ],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(plan_b.status(), PlanStatus::Blocked);
    for key in ["app:app1", "lib:lib1"] {
        let action = plan_b
            .actions()
            .iter()
            .find(|a| a.installed.as_ref().is_some_and(|i| i.key == key))
            .unwrap();
        assert_eq!(
            action.kind,
            ReconciledActionKind::Conflict {
                reasons: vec![ConflictReason::RequiredByInstalledDependents]
            }
        );
    }

    // Scenario C: removing `[solo, mystery]` without confirming `mystery` -> `solo` MUST see
    // `mystery` still remaining and require IncompleteReverseDependencies confirmation!
    let snap_c = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![
            installed_record(&fixture, "solo", "solo1"),
            unknown_record("mystery", "mystery.jar", InstalledOrigin::Unknown),
        ],
    };
    let plan_c = reconcile_with(
        &[&fixture],
        request(&[]),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap_c,
            removals: &[
                RemovalRequest::ByKey("solo:solo1".into()),
                RemovalRequest::ByKey("mystery".into()),
            ],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(plan_c.status(), PlanStatus::Blocked);
    let solo_action = plan_c
        .actions()
        .iter()
        .find(|a| a.installed.as_ref().is_some_and(|i| i.key == "solo:solo1"))
        .unwrap();
    assert!(matches!(
        solo_action.kind,
        ReconciledActionKind::RequiresConfirmation { .. }
    ));
    assert!(
        solo_action
            .confirmation
            .as_ref()
            .unwrap()
            .reasons
            .contains(&ConfirmationReason::IncompleteReverseDependencies)
    );
}

#[test]
fn blocked_removal_is_not_shadowed_by_conflict_replacement_and_cross_source_incompatibility_holds()
{
    // 1. Blocked removal of `lib` + new mod requiring `lib >=2.0.0` must preserve the removal conflict.
    let fixture = Fixture::new([
        versioned_details(
            "keep",
            "keep1",
            "1.0.0",
            1,
            vec![dep_constraint("keep1", "lib", "=1.0.0")],
        ),
        versioned_details(
            "newmod",
            "n1",
            "1.0.0",
            1,
            vec![dep_constraint("n1", "lib", ">=2.0.0")],
        ),
        versioned_details("lib", "lib1", "1.0.0", 1, vec![]),
        versioned_details("lib", "lib2", "2.0.0", 2, vec![]),
    ]);
    let base_inputs = inputs(&fixture);
    let policy = InstallationPolicy::default();
    let choices = BTreeSet::new();
    let snap = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![
            installed_record(&fixture, "keep", "keep1"),
            installed_record(&fixture, "lib", "lib1"),
        ],
    };
    let plan = reconcile_with(
        &[&fixture],
        request(&[root("newmod", "n1")]),
        &base_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snap,
            removals: &[RemovalRequest::ByKey("lib:lib1".into())],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(plan.status(), PlanStatus::Blocked);
    let lib_action = plan
        .actions()
        .iter()
        .find(|a| a.installed.as_ref().is_some_and(|i| i.key == "lib:lib1"))
        .unwrap();
    assert_eq!(
        lib_action.kind,
        ReconciledActionKind::Conflict {
            reasons: vec![ConflictReason::RequiredByInstalledDependents]
        }
    );

    // 2. Cross-source ExplicitIncompatibility still triggers under default allow_source_alternatives == false.
    let modrinth = Fixture::new([
        versioned_details(
            "guard",
            "g1",
            "1.0.0",
            1,
            vec![dependency("g1", "lib", DependencyKind::Incompatible)],
        ),
        versioned_details("lib", "lib1", "1.0.0", 1, vec![]),
    ]);
    let mut cf_v = versioned_details("unused", "unused", "2.0.0", 2, vec![]);
    let cf_proj = ProjectId(SourceId::Curseforge(123.try_into().unwrap()));
    let cf_ver = VersionId(SourceId::Curseforge(456.try_into().unwrap()));
    cf_v.version.project = cf_proj.clone();
    cf_v.version.id = cf_ver.clone();
    cf_v.files[0].id = FileId {
        version: cf_ver.clone(),
        external_file: key("cf-lib-2.0.0.jar"),
    };
    let mut cf = Fixture::new([cf_v]);
    cf.source = Source::Curseforge;

    let mut combined = inputs(&modrinth);
    combined.metadata.extend(inputs(&cf).metadata);

    let m_proj: Project = serde_json::from_value(serde_json::json!({
        "id":{"source":"modrinth","id":"lib"}, "title":"Shared Lib","slug":"shared-lib","kinds":["mod"],
        "provenance":{"fetched_at_unix_ms":100,"source_metadata":{"wiki_url":"https://curseforge.com/minecraft/mc-mods/shared-lib"}}
    })).unwrap();
    let c_proj: Project = serde_json::from_value(serde_json::json!({
        "id":{"source":"curseforge","id":123}, "title":"Shared Lib","slug":"shared-lib","kinds":["mod"],
        "provenance":{"fetched_at_unix_ms":100,"official_url":"https://www.curseforge.com/minecraft/mc-mods/shared-lib/","source_metadata":{"wikiUrl":"https://modrinth.com/mod/shared-lib"}}
    })).unwrap();
    let memberships = CatalogMatching::new(100).observe(&[m_proj, c_proj]);
    let cf_snap = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![
            installed_record(&modrinth, "guard", "g1"),
            installed_record(&modrinth, "lib", "lib1"),
        ],
    };
    let cf_root = Selection {
        project: cf_proj,
        version: cf_ver,
        file: None,
    };
    let incompat = reconcile_with(
        &[&modrinth, &cf],
        ResolveRequest {
            memberships: &memberships,
            ..request(std::slice::from_ref(&cf_root))
        },
        &combined,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &cf_snap,
            removals: &[],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(incompat.status(), PlanStatus::Blocked);
    let lib_incompat = incompat
        .actions()
        .iter()
        .find(|a| a.installed.as_ref().is_some_and(|i| i.key == "lib:lib1"))
        .unwrap();
    assert!(
        lib_incompat
            .reverse_impact
            .as_ref()
            .unwrap()
            .dependents
            .iter()
            .any(|d| d.kind == DependentKind::ExplicitIncompatibility)
    );
}

#[test]
fn freshness_hashes_observation_provenance_and_malformed_versions_are_indeterminate() {
    // 1. Malformed SemVer build metadata and trailing Maven hyphen are Indeterminate(UnsupportedFormat).
    assert_eq!(
        crate::dependencies::compatibility::versions::compare_versions(
            &Loader::Fabric,
            Some("1.0.0+"),
            Some("2.0.0")
        ),
        VersionOrder::Indeterminate(VersionOrderUncertainty::UnsupportedFormat)
    );
    assert_eq!(
        crate::dependencies::compatibility::versions::compare_versions(
            &Loader::Fabric,
            Some("1.0.0+bad!"),
            Some("2.0.0")
        ),
        VersionOrder::Indeterminate(VersionOrderUncertainty::UnsupportedFormat)
    );
    assert_eq!(
        crate::dependencies::compatibility::versions::compare_versions(
            &Loader::Forge,
            Some("1.0.0-"),
            Some("1.0.0")
        ),
        VersionOrder::Indeterminate(VersionOrderUncertainty::UnsupportedFormat)
    );

    // 2. Mutating observation provenance (e.g. source_metadata["identity"]) changes SnapshotFingerprint.
    let fixture = Fixture::new([versioned_details("a", "a1", "1.0.0", 1, vec![])]);
    let base_inputs = inputs(&fixture);
    let policy = InstallationPolicy::default();
    let choices = BTreeSet::new();
    let snap = InstalledSnapshot::default();
    let mut obs1 =
        DependencyObservation::from_provider(&project("a"), &version("a1"), required("a1", "b"))
            .unwrap();
    let mut obs2 = obs1.clone();
    obs1.provenance.source_metadata.insert(
        "identity".into(),
        serde_json::Value::String("confirmed".into()),
    );
    obs2.provenance.source_metadata.insert(
        "identity".into(),
        serde_json::Value::String("ambiguous_title".into()),
    );
    let roots = [root("a", "a1")];
    let recon = ReconciliationRequest {
        policy: &policy,
        relationship_choices: &choices,
        snapshot: &snap,
        removals: &[],
        confirmations: &[],
    };
    let fp1 = compute_freshness_snapshot(
        &ResolveRequest {
            observations: std::slice::from_ref(&obs1),
            ..request(&roots)
        },
        &base_inputs,
        &recon,
    )
    .unwrap();
    let fp2 = compute_freshness_snapshot(
        &ResolveRequest {
            observations: std::slice::from_ref(&obs2),
            ..request(&roots)
        },
        &base_inputs,
        &recon,
    )
    .unwrap();
    assert_ne!(fp1.snapshot_fingerprint, fp2.snapshot_fingerprint);

    // 3. Uninstalled sibling file of an installed Alpha version is still rejected under ReleaseOnly.
    let mut alpha_v = versioned_details("a", "a_alpha", "1.0.0-alpha.1", 1, vec![]);
    alpha_v.version.channel = Some(ReleaseChannel::Alpha);
    let mut sibling = jar(&version("a_alpha"), "a-sibling.jar");
    sibling.primary = Some(false);
    sibling.size_bytes = Some(1_024);
    alpha_v.files.push(sibling.clone());
    let mut dep_edge = required("b1", "a");
    dep_edge.target_version = Some(version("a_alpha"));
    dep_edge.filename = Some("a-sibling.jar".into());
    let b_v = versioned_details("b", "b1", "1.0.0", 1, vec![dep_edge]);
    let alpha_fixture = Fixture::new([alpha_v, b_v]);
    let alpha_inputs = inputs(&alpha_fixture);
    let alpha_snap = InstalledSnapshot {
        profile_revision: Uuid::new_v4(),
        entries: vec![installed_record(&alpha_fixture, "a", "a_alpha")],
    };
    let sibling_plan = reconcile_with(
        &[&alpha_fixture],
        request(&[root("b", "b1")]),
        &alpha_inputs,
        &ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &alpha_snap,
            removals: &[],
            confirmations: &[],
        },
        CancellationToken::new(),
    )
    .unwrap();
    assert!(
        !sibling_plan.files().iter().any(|f| f.file.id == sibling.id),
        "uninstalled sibling file of excluded Alpha channel must not be installed"
    );
}

#[test]
#[ignore = "run separately in release mode for timing"]
fn measure_reconciliation_overhead() {
    for size in [100usize, 500, 1_000] {
        // Build `size` installed files forming a bounded DAG (plus 1 upgrade target and 1 new root).
        let mut all_versions = Vec::with_capacity(size + 2);
        for index in 0..size {
            let id = format!("p{index}");
            let ver = format!("v{index}");
            let mut deps = Vec::new();
            if index > 0 && index < 50 {
                deps.push(dep_constraint(&ver, "p0", ">=1.0.0"));
            }
            all_versions.push(versioned_details(&id, &ver, "1.0.0", 1, deps));
        }
        // Upgrade candidate for p0 (1.0.0 -> 2.0.0) and a new mod requiring p0 >= 1.0.0.
        all_versions.push(versioned_details("p0", "v0_up", "2.0.0", 2, vec![]));
        all_versions.push(versioned_details(
            "newmod",
            "new1",
            "1.0.0",
            1,
            vec![dep_constraint("new1", "p0", ">=1.0.0")],
        ));

        let fixture = Fixture::new(all_versions);
        let base_inputs = inputs(&fixture);
        let entries: Vec<InstalledRecord> = (0..size)
            .map(|index| installed_record(&fixture, &format!("p{index}"), &format!("v{index}")))
            .collect();
        let snapshot = InstalledSnapshot {
            profile_revision: Uuid::new_v4(),
            entries,
        };
        let policy = InstallationPolicy::default();
        let choices = BTreeSet::new();
        let removals = [RemovalRequest::ByKey(format!(
            "p{}:v{}",
            size - 1,
            size - 1
        ))];
        let roots = [root("newmod", "new1"), root("p0", "v0_up")];
        let req = ResolveRequest {
            revision: Uuid::new_v4(),
            ..request(&roots)
        };
        let recon = ReconciliationRequest {
            policy: &policy,
            relationship_choices: &choices,
            snapshot: &snapshot,
            removals: &removals,
            confirmations: &[],
        };

        let limits = ResolveLimits {
            nodes: 2_048,
            edges: 8_192,
            requests: 4_096,
            ..ResolveLimits::default()
        };
        let resolver = Resolver::new([&fixture as &dyn ContentProvider], limits).unwrap();

        let mut total_us = Vec::new();
        let mut freshness_us = Vec::new();
        let mut total_reads = 0usize;
        for run_idx in 0..21 {
            fixture.detail_reads.lock().unwrap().clear();
            fixture.page_reads.lock().unwrap().clear();

            let fp_start = WallClock::now();
            let fp = compute_freshness_snapshot(&req, &base_inputs, &recon).unwrap();
            freshness_us.push(fp_start.elapsed().as_micros());

            let start = WallClock::now();
            let plan = tauri::async_runtime::block_on(resolver.preview_reconciliation(
                req.clone(),
                &base_inputs,
                &recon,
                CancellationToken::new(),
            ))
            .unwrap();
            total_us.push(start.elapsed().as_micros());

            assert_eq!(plan.status(), PlanStatus::FullyResolved);
            assert_eq!(plan.verify_executable(&fp), FreshnessCheck::Fresh);
            assert_eq!(plan.download_estimate().files, 2);
            if run_idx == 0 {
                total_reads = fixture.detail_reads.lock().unwrap().values().sum::<usize>()
                    + fixture.page_reads.lock().unwrap().values().sum::<usize>();
            }
        }
        total_us[1..].sort_unstable();
        freshness_us[1..].sort_unstable();
        println!(
            "files={size} total_us={}/{}/{} freshness_us={}/{}/{} provider_reads={total_reads} network_requests=0 network_us=0",
            total_us[0],
            total_us[10].midpoint(total_us[11]),
            total_us[19],
            freshness_us[0],
            freshness_us[10].midpoint(freshness_us[11]),
            freshness_us[19],
        );
    }
}
