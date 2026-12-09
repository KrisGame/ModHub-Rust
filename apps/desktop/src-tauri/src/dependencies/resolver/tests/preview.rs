use super::{compatibility::inputs, *};
use crate::dependencies::{
    discovery::DiscoveryCatalog,
    resolver::preview::{DownloadEstimate, FileAction, InstallPlan, PlanStatus},
};

fn preview(
    fixture: &Fixture,
    request: ResolveRequest<'_>,
    inputs: &Inputs<'_>,
    cancel: CancellationToken,
) -> Result<InstallPlan, SourceError> {
    let resolver =
        Resolver::new([fixture as &dyn ContentProvider], ResolveLimits::default()).unwrap();
    tauri::async_runtime::block_on(resolver.preview_installation(request, inputs, cancel))
}

#[test]
fn plan_retains_exact_selection_and_provenance_and_counts_the_shared_file_once() {
    let mut a = details(
        "a",
        "a1",
        1,
        vec![
            required("a1", "c"),
            dependency("a1", "optional", DependencyKind::Optional),
        ],
    );
    let b = details("b", "b1", 1, vec![required("b1", "c")]);
    let mut c = details("c", "c1", 1, vec![]);
    let mut exact = jar(&a.version.id, "chosen.jar");
    exact.primary = Some(false);
    exact.size_bytes = Some(u64::MAX);
    exact.provenance.api_version = Some("v2".into());
    exact.provenance.fetched_at_unix_ms = Some(42);
    exact.provenance.official_url = Some("https://example.invalid/project/version".into());
    c.files[0].size_bytes = Some(u64::MAX);
    let mut provider_file = exact.clone();
    provider_file.provenance.source_metadata.insert(
        "opaque".into(),
        serde_json::Value::String("x".repeat(4_096)),
    );
    a.files.push(provider_file);
    let fixture = Fixture::new([a, b, c]);
    let inputs = inputs(&fixture);
    let selections = [
        Selection {
            file: Some(exact.id.clone()),
            ..root("a", "a1")
        },
        root("b", "b1"),
    ];
    let observations = DiscoveryCatalog::default().discover(
        &project("a"),
        "Requires [Fabric API](https://modrinth.com/mod/fabric-api).",
        Some(15),
    );
    let revision = Uuid::new_v4();
    let build = |roots| {
        preview(
            &fixture,
            ResolveRequest {
                revision,
                observations: &observations,
                ..request(roots)
            },
            &inputs,
            CancellationToken::new(),
        )
        .unwrap()
    };
    let plan = build(&selections);
    fixture.assert_no_repeated_reads();
    assert_eq!(
        plan,
        build(&[
            selections[1].clone(),
            selections[0].clone(),
            selections[1].clone(),
        ])
    );
    assert_eq!(plan.revision(), revision);
    assert_eq!(plan.selections(), selections);
    assert_eq!(plan.status(), PlanStatus::FullyResolved);
    assert_eq!(plan.compatibility().state, State::CompatibleMetadata);
    assert_eq!(plan.files()[0].file, exact);
    assert_eq!(plan.files()[0].action, FileAction::Add);
    assert!(plan.files()[0].selected_by_user);
    let shared = &plan.files()[2];
    assert!(!shared.selected_by_user);
    assert_eq!(plan.graph().nodes[shared.node].project, project("c"));
    assert_eq!(plan.graph().nodes[shared.node].version, version("c1"));
    assert_eq!(shared.required_by.len(), 2);
    for &edge in &shared.required_by {
        assert_eq!(plan.graph().edges[edge].to, Some(shared.node));
        assert_eq!(plan.graph().edges[edge].role, EdgeRole::Required);
    }
    for role in [EdgeRole::Advisory, EdgeRole::Inferred] {
        assert!(
            plan.graph()
                .edges
                .iter()
                .any(|edge| edge.role == role && edge.to.is_none())
        );
    }
    assert_eq!(
        plan.download_estimate(),
        DownloadEstimate {
            files: 3,
            known_bytes: 2 * u128::from(u64::MAX),
            unknown_sizes: 1,
        }
    );
}

#[test]
fn unknown_and_missing_dependency_are_partial_and_a_conflict_blocks_the_plan() {
    let fixture = Fixture::new([
        details(
            "a",
            "a1",
            1,
            vec![
                required("a1", "missing"),
                dependency("a1", "b", DependencyKind::Incompatible),
            ],
        ),
        details("b", "b1", 1, vec![]),
    ]);
    let mut inputs = inputs(&fixture);
    inputs.java_version = None;
    let a = root("a", "a1");
    let partial = preview(
        &fixture,
        request(std::slice::from_ref(&a)),
        &inputs,
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(partial.status(), PlanStatus::PartiallyResolved);
    assert_eq!(partial.compatibility().state, State::Unknown);
    assert_eq!(partial.environment().java_version, None);
    assert_eq!(partial.files().len(), 1);
    assert!(partial.compatibility().findings.iter().any(|finding| {
        finding.issue.edge.is_some_and(|id| {
            let edge = &partial.graph().edges[id];
            edge.role == EdgeRole::Required && edge.to.is_none()
        })
    }));

    let conflict = preview(
        &fixture,
        request(&[a, root("b", "b1")]),
        &inputs,
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(conflict.status(), PlanStatus::Blocked);
    assert_eq!(conflict.compatibility().state, State::Incompatible);
    assert!(
        conflict
            .compatibility()
            .findings
            .iter()
            .any(|finding| { matches!(finding.issue.problem, Problem::Incompatible { .. }) })
    );
}

#[test]
fn restricted_access_has_no_download_action() {
    for access in [
        DownloadAccess::Blocked,
        DownloadAccess::Manual {
            official_url: "https://example.invalid/official".into(),
        },
        DownloadAccess::Unknown,
    ] {
        let mut a = details("a", "a1", 1, vec![]);
        a.files[0].download = access;
        let selection = Selection {
            file: Some(a.files[0].id.clone()),
            ..root("a", "a1")
        };
        let fixture = Fixture::new([a]);
        let plan = preview(
            &fixture,
            request(std::slice::from_ref(&selection)),
            &inputs(&fixture),
            CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(plan.status(), PlanStatus::Blocked);
        assert_eq!(plan.download_estimate(), DownloadEstimate::default());
        assert!(plan.files().is_empty());
        let issue = &plan.compatibility().findings[0].issue;
        assert_eq!(
            issue.problem,
            if matches!(
                fixture.versions[&selection.version].files[0].download,
                DownloadAccess::Unknown
            ) {
                Problem::DownloadAccessUnknown
            } else {
                Problem::AutomaticDownloadForbidden
            }
        );
        assert_eq!(issue.root.as_ref(), Some(&selection));
    }
}

#[test]
fn loader_change_recomputes_compatibility_and_revision() {
    let fixture = Fixture::new([details("a", "a1", 1, vec![])]);
    let mut inputs = inputs(&fixture);
    let roots = [root("a", "a1")];
    let original = preview(&fixture, request(&roots), &inputs, CancellationToken::new()).unwrap();
    inputs.java_version = None;
    let unknown = preview(&fixture, request(&roots), &inputs, CancellationToken::new()).unwrap();
    assert!(unknown.graph().is_complete());
    assert_eq!(unknown.compatibility().state, State::Unknown);
    assert_eq!(unknown.status(), PlanStatus::PartiallyResolved);
    let revision = Uuid::new_v4();
    let changed = preview(
        &fixture,
        ResolveRequest {
            revision,
            loader: Loader::Forge,
            ..request(&roots)
        },
        &inputs,
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(original.status(), PlanStatus::FullyResolved);
    assert_eq!(changed.status(), PlanStatus::Blocked);
    assert_eq!(changed.environment().loader, Loader::Forge);
    assert_eq!(changed.revision(), revision);
    assert_ne!(original.revision(), changed.revision());
}

#[test]
fn cancelled_requests_and_invalid_installed_entries_do_not_publish_a_plan() {
    let fixture = Fixture::new([details("a", "a1", 1, vec![])]);
    let roots = [root("a", "a1")];
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert_eq!(
        preview(&fixture, request(&roots), &inputs(&fixture), cancel),
        Err(SourceError::Cancelled)
    );
    let invalid_installed = [Selection {
        file: None,
        ..roots[0].clone()
    }];
    let invalid_inputs = Inputs {
        installed: &invalid_installed,
        ..inputs(&fixture)
    };
    assert_eq!(
        preview(
            &fixture,
            request(&roots),
            &invalid_inputs,
            CancellationToken::new(),
        ),
        Err(SourceError::InvalidRequest)
    );
    assert!(fixture.detail_reads.lock().unwrap().is_empty());

    let valid_installed = [Selection {
        file: Some(fixture.versions[&version("a1")].files[0].id.clone()),
        ..roots[0].clone()
    }];
    let valid_inputs = Inputs {
        installed: &valid_installed,
        ..inputs(&fixture)
    };
    let kept = preview(
        &fixture,
        request(&roots),
        &valid_inputs,
        CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(kept.status(), PlanStatus::FullyResolved);
    assert_eq!(kept.files()[0].action, FileAction::Keep);
    assert_eq!(kept.download_estimate(), DownloadEstimate::default());
}
