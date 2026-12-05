use super::*;
use crate::dependencies::compatibility::{
    Assessment, Code, Constraint, Environment, Field, Metadata, Side, assess, versions::evaluate,
};

fn runtime(expression: &str) -> Constraint {
    Constraint {
        syntax: Syntax::Fabric,
        expression: expression.into(),
    }
}

pub(super) fn inputs(fixture: &Fixture) -> Inputs<'static> {
    Inputs {
        loader_version: Some("0.16.4".into()),
        java_version: Some("21.0.2+13".into()),
        side: Some(Side::Client),
        metadata: fixture
            .versions
            .values()
            .flat_map(|details| {
                details.files.iter().map(|file| {
                    (
                        Subject::File(file.id.clone()),
                        vec![Metadata {
                            kind: Some(ContentKind::Mod),
                            game_versions: details.version.game_versions.clone(),
                            loaders: details.version.loaders.clone(),
                            loader_versions: Some(vec![runtime(">=0.15 <0.17")]),
                            java_versions: Some(vec![runtime(">=17")]),
                            sides: Some(vec![Side::Client, Side::Server]),
                            mod_ids: Some(vec![format!("{:?}", details.version.project)]),
                            ..Default::default()
                        }],
                    )
                })
            })
            .collect(),
        ..Default::default()
    }
}

fn run(fixture: &Fixture, roots: &[Selection], input: &Inputs<'_>) -> Resolution {
    let resolver =
        Resolver::new([fixture as &dyn ContentProvider], ResolveLimits::default()).unwrap();
    tauri::async_runtime::block_on(resolver.resolve_compatible(
        request(roots),
        input,
        CancellationToken::new(),
    ))
    .unwrap()
}

fn constraint(origin: &str, target: &str, raw: &str) -> Dependency {
    let mut row = required(origin, target);
    row.constraint = Some(raw.into());
    row
}

fn release(
    project: &str,
    version: &str,
    order: u64,
    number: &str,
    dependencies: Vec<Dependency>,
) -> VersionDetails {
    let mut details = details(project, version, order, dependencies);
    details.version.version_number = Some(number.into());
    details
}

#[test]
fn fabric_predicates_cover_extended_semantic_and_opaque_versions() {
    for (raw, actual, expected) in [
        ("=1.2", "1.2.0+build", Verdict::Match),
        (">1.2.3.4 <2", "1.2.3.5", Verdict::Match),
        (">=1.2 <2", "2.0", Verdict::Mismatch),
        ("[\"1.0\",\">=2 <3\"]", "2.1", Verdict::Match),
        ("~1.2", "1.3-rc.1", Verdict::Mismatch),
        ("^0.2", "0.9", Verdict::Match),
        ("1.2.x", "1.2-rc.1", Verdict::Match),
        (">1.2- <1.2", "1.2-rc.10", Verdict::Match),
        (">=1.2-rc.10", "1.2-rc.2", Verdict::Mismatch),
        ("=build_2025", "build_2025", Verdict::Match),
        (">build_2025", "build_2026", Verdict::Unsupported),
        (">=1 || 2", "1", Verdict::Unsupported),
        ("=>1", "1", Verdict::Unsupported),
    ] {
        assert_eq!(
            evaluate(Syntax::Fabric, raw, Some(actual)),
            expected,
            "{raw} vs {actual}"
        );
    }
}

#[test]
fn quilt_composition_and_prerelease_interval_boundaries() {
    for (raw, actual, expected) in [
        ("1.2", "1.9", Verdict::Match),
        ("=1.2", "1.9", Verdict::Mismatch),
        ("^1.2", "2.0-rc.1", Verdict::Match),
        ("1.2.x", "1.2-rc.1", Verdict::Mismatch),
        (
            "{\"all\":[\">=1\",{\"any\":[\"<2\",\"=3\"]}]}",
            "3",
            Verdict::Match,
        ),
        (
            "{\"all\":[\">=1\",{\"any\":[\"<2\",\"=3\"]}]}",
            "2.5",
            Verdict::Mismatch,
        ),
        (">=release_2", "release_3", Verdict::Unsupported),
        ("{\"not\":[\"1\"]}", "1", Verdict::Unsupported),
    ] {
        assert_eq!(
            evaluate(Syntax::Quilt, raw, Some(actual)),
            expected,
            "{raw} vs {actual}"
        );
    }
}

#[test]
fn forge_and_neoforge_ranges_use_maven_qualifiers_and_unions() {
    for (raw, actual, expected) in [
        ("[47]", "47.0.0-final", Verdict::Match),
        ("(,1.0],[1.2,)", "1.1", Verdict::Mismatch),
        ("(,1.0],[1.2,)", "1.2", Verdict::Match),
        ("[21.1.0-beta,21.2)", "21.1.0-rc2", Verdict::Match),
        ("[21.1.0,)", "21.1.0-rc2", Verdict::Mismatch),
        ("[21.1.0,)", "21.1.0-sp", Verdict::Match),
        ("[47.1,)", "47.1-nightly.custom", Verdict::Unsupported),
        ("[nightly.custom]", "nightly.custom", Verdict::Match),
        ("47.1", "47.1", Verdict::Unsupported),
        ("[47,)", "46.9.9", Verdict::Mismatch),
        ("[2,1]", "1", Verdict::Unsupported),
        ("[1,3],[2,4]", "2", Verdict::Unsupported),
    ] {
        assert_eq!(
            evaluate(Syntax::Maven, raw, Some(actual)),
            expected,
            "{raw} vs {actual}"
        );
    }
    assert_eq!(
        evaluate(Syntax::Maven, "[17,)", None),
        Verdict::MissingVersion
    );
}

#[test]
fn compatible_mod_set_and_exact_required_version() {
    let fixture = Fixture::new([
        details("a", "a1", 1, vec![constraint("a1", "b", "=1")]),
        details("b", "b1", 1, vec![]),
        details("b", "b2", 2, vec![]),
    ]);
    let result = run(&fixture, &[root("a", "a1")], &inputs(&fixture));
    assert_eq!(result.graph.nodes[1].version, version("b1"));
    assert_eq!(
        result.compatibility.unwrap().state,
        State::CompatibleMetadata
    );
}

#[test]
fn joint_constraints_find_a_version_neither_branch_selects_first() {
    let fixture = Fixture::new([
        details("a", "a1", 1, vec![constraint("a1", "lib", ">=1.8 <2")]),
        details("b", "b1", 1, vec![constraint("b1", "lib", ">=1.3 <1.9")]),
        release(
            "lib",
            "lib19",
            5,
            "1.9",
            vec![required("lib19", "discarded")],
        ),
        release("lib", "lib13", 4, "1.3", vec![]),
        release("lib", "lib18", 3, "1.8", vec![required("lib18", "base")]),
        details("base", "base", 1, vec![]),
    ]);
    let mut roots = [root("a", "a1"), root("b", "b1")];
    let input = inputs(&fixture);
    let result = run(&fixture, &roots, &input);
    assert!(result.graph.is_complete(), "{:?}", result.graph.issues);
    assert_eq!(result.graph.nodes.len(), 4);
    assert_eq!(result.graph.nodes[2].version, version("lib18"));
    assert_eq!(result.graph.edges[0].to, result.graph.edges[1].to);
    assert_eq!(
        result.compatibility.as_ref().unwrap().state,
        State::CompatibleMetadata
    );
    roots.reverse();
    assert_eq!(result, run(&fixture, &roots, &input));
}

#[test]
fn disjoint_transitive_requirements_keep_both_paths() {
    let fixture = Fixture::new([
        details("a", "a1", 1, vec![required("a1", "b"), required("a1", "c")]),
        details("b", "b1", 1, vec![constraint("b1", "lib", "<2")]),
        details("c", "c1", 1, vec![constraint("c1", "lib", ">=2")]),
        details("lib", "lib1", 1, vec![]),
        details("lib", "lib2", 2, vec![]),
    ]);
    let result = run(&fixture, &[root("a", "a1")], &inputs(&fixture));
    let report = result.compatibility.unwrap();
    assert_eq!(report.state, State::Incompatible);
    let conflict = report
        .findings
        .iter()
        .find(|f| matches!(f.issue.problem, Problem::VersionConflict { .. }))
        .unwrap();
    assert_eq!(conflict.paths, [vec![0, 2], vec![1, 3]]);
}

#[test]
fn retry_recovers_from_a_transitive_mismatch_without_changing_pins() {
    let mut broken = details("c", "c1", 1, vec![]);
    broken.version.game_versions = Some(vec![GameVersion(key("1.21"))]);
    let fixture = Fixture::new([
        details("a", "a1", 1, vec![required("a1", "b")]),
        details("b", "b2", 2, vec![required("b2", "c")]),
        details("b", "b1", 1, vec![]),
        broken,
    ]);
    let result = run(&fixture, &[root("a", "a1")], &inputs(&fixture));
    assert_eq!(result.stats.passes, 2);
    assert_eq!(result.graph.nodes[1].version, version("b1"));
    assert_eq!(result.graph.edges.len(), 1);
    assert_eq!(
        result.compatibility.unwrap().state,
        State::CompatibleMetadata
    );
}

#[test]
fn conflicting_version_evidence_survives_a_compatible_exact_file() {
    let fixture = Fixture::new([details("a", "a1", 1, vec![])]);
    let mut input = inputs(&fixture);
    input.metadata.insert(
        Subject::Version(version("a1")),
        vec![Metadata {
            loaders: Some(vec![Loader::Forge]),
            ..Default::default()
        }],
    );
    let report = run(&fixture, &[root("a", "a1")], &input)
        .compatibility
        .unwrap();
    assert_eq!(report.state, State::PotentialConflict);
    assert!(
        report.nodes[&0][0]
            .reasons
            .iter()
            .any(|r| r.field == Field::Loader && r.code == Code::ConflictingMetadata)
    );
}

#[test]
fn side_scoped_dependencies_only_bind_in_the_declared_environment() {
    let fixture = Fixture::new([details("a", "a1", 1, vec![]), details("b", "b1", 1, vec![])]);
    let mut observation =
        DependencyObservation::from_provider(&project("a"), &version("a1"), required("a1", "b"))
            .unwrap();
    observation.context.sides = Some(vec![Side::Server]);
    let resolver =
        Resolver::new([&fixture as &dyn ContentProvider], ResolveLimits::default()).unwrap();
    for (side, expected_nodes, expected_state) in [
        (Some(Side::Client), 1, State::CompatibleMetadata),
        (Some(Side::Server), 2, State::CompatibleMetadata),
        (None, 1, State::Unknown),
    ] {
        let input = Inputs {
            side,
            ..inputs(&fixture)
        };
        let result = tauri::async_runtime::block_on(resolver.resolve_compatible(
            ResolveRequest {
                observations: std::slice::from_ref(&observation),
                ..request(&[root("a", "a1")])
            },
            &input,
            CancellationToken::new(),
        ))
        .unwrap();
        assert_eq!(result.graph.nodes.len(), expected_nodes);
        assert_eq!(result.compatibility.unwrap().state, expected_state);
    }
}

#[test]
fn unknown_required_expression_and_missing_version_are_explained() {
    for (raw, number, expected) in [
        ("^1 || v2", Some("1"), Verdict::Unsupported),
        (">=1", None, Verdict::MissingVersion),
    ] {
        let mut b = details("b", "b1", 1, vec![]);
        b.version.version_number = number.map(str::to_owned);
        let fixture = Fixture::new([details("a", "a1", 1, vec![constraint("a1", "b", raw)]), b]);
        let result = run(&fixture, &[root("a", "a1")], &inputs(&fixture));
        assert_eq!(result.compatibility.as_ref().unwrap().state, State::Unknown);
        assert!(problems(&result).iter().any(|issue| matches!(issue,
            Problem::VersionConstraint { expected: expression, verdict, .. } if expression == raw && *verdict == expected)));
    }
}

#[test]
fn installed_file_is_pinned_and_optional_absence_does_not_expand_graph() {
    let fixture = Fixture::new([
        details(
            "a",
            "a1",
            1,
            vec![
                constraint("a1", "lib", ">=2"),
                dependency("a1", "opt", DependencyKind::Optional),
            ],
        ),
        details("lib", "lib1", 1, vec![]),
        details("lib", "lib2", 2, vec![]),
        details("opt", "opt1", 1, vec![]),
    ]);
    let installed = [Selection {
        file: Some(jar(&version("lib1"), "mod.jar").id),
        ..root("lib", "lib1")
    }];
    let input = Inputs {
        installed: &installed,
        ..inputs(&fixture)
    };
    let result = run(&fixture, &[root("a", "a1")], &input);
    assert_eq!(result.graph.nodes.len(), 2);
    assert_eq!(result.graph.nodes[1].version, version("lib1"));
    assert_eq!(
        result.compatibility.as_ref().unwrap().state,
        State::Incompatible
    );
    assert!(matches!(
        problems(&result).as_slice(),
        [Problem::VersionConstraint {
            verdict: Verdict::Mismatch,
            ..
        }]
    ));
}

#[test]
fn explicit_incompatibility_and_optional_constraint_apply_to_selected_files() {
    for (kind, state) in [
        (DependencyKind::Incompatible, State::Incompatible),
        (DependencyKind::Optional, State::PotentialConflict),
    ] {
        let mut blocked = dependency("a1", "b", kind.clone());
        blocked.constraint = Some(
            if kind == DependencyKind::Incompatible {
                ">=1"
            } else {
                ">=2"
            }
            .into(),
        );
        let fixture = Fixture::new([
            details("a", "a1", 1, vec![blocked]),
            details("b", "b1", 1, vec![]),
        ]);
        let result = run(
            &fixture,
            &[root("a", "a1"), root("b", "b1")],
            &inputs(&fixture),
        );
        assert_eq!(result.compatibility.unwrap().state, state);
    }
}

#[test]
fn game_and_loader_mismatches_report_expected_and_actual() {
    let mut b = details("b", "b1", 1, vec![]);
    b.version.game_versions = Some(vec![GameVersion(key("1.21"))]);
    b.version.loaders = Some(vec![Loader::NeoForge]);
    let fixture = Fixture::new([details("a", "a1", 1, vec![required("a1", "b")]), b]);
    let report = run(&fixture, &[root("a", "a1")], &inputs(&fixture))
        .compatibility
        .unwrap();
    assert_eq!(report.state, State::Incompatible);
    let Problem::ArtifactCompatibility(assessment) = &report.findings[0].issue.problem else {
        panic!("missing artifact report");
    };
    for (field, expected, actual) in [
        (Field::GameVersion, "1.21", "1.20.1"),
        (Field::Loader, "NeoForge", "Fabric"),
    ] {
        assert!(assessment.reasons.iter().any(|r| r.field == field
            && r.code == Code::Mismatch
            && r.expected == [expected]
            && r.actual.as_deref() == Some(actual)));
    }
    assert_eq!(report.findings[0].paths, [vec![0]]);
}

#[test]
fn file_evidence_is_scoped_and_explicit_selection_is_preserved() {
    let mut a = details("a", "a1", 1, vec![]);
    let other = jar(&a.version.id, "other.jar");
    let primary = a.files[0].id.clone();
    a.files.push(other.clone());
    let fixture = Fixture::new([a]);
    let mut input = inputs(&fixture);
    let primary_records = input
        .metadata
        .remove(&Subject::File(primary.clone()))
        .unwrap();
    input
        .metadata
        .insert(Subject::Project(project("a")), primary_records.clone());
    input
        .metadata
        .insert(Subject::Version(version("a1")), primary_records);
    let roots = [Selection {
        file: Some(primary.clone()),
        ..root("a", "a1")
    }];
    let result = run(&fixture, &roots, &input);
    assert_eq!(result.graph.nodes[0].file, primary);
    assert_eq!(result.compatibility.unwrap().state, State::Unknown);
    let result = run(&fixture, &[root("a", "a1")], &input);
    assert_eq!(result.graph.nodes[0].file, other.id);
    assert_eq!(
        result.compatibility.unwrap().state,
        State::CompatibleMetadata
    );
}

#[test]
fn java_loader_version_side_and_conflicting_evidence() {
    let a = details("a", "a1", 1, vec![]);
    let file = Subject::File(a.files[0].id.clone());
    let fixture = Fixture::new([a]);
    let mut input = inputs(&fixture);
    let records = input.metadata.get_mut(&file).unwrap();
    records[0].sides = Some(vec![Side::Client]);
    let environment = Environment {
        game_version: GameVersion(key("1.20.1")),
        loader: Loader::Fabric,
        java_version: Some("8".into()),
        loader_version: Some("0.14".into()),
        side: Some(Side::Server),
    };
    let Assessment { state, reasons, .. } = assess(file.clone(), &environment, records);
    assert_eq!(state, State::Incompatible);
    for field in [Field::Java, Field::Side, Field::LoaderVersion] {
        assert!(
            reasons
                .iter()
                .any(|r| r.field == field && r.code == Code::Mismatch)
        );
    }
    records.push(Metadata {
        sides: Some(vec![Side::Server]),
        ..Default::default()
    });
    let environment = Environment {
        java_version: input.java_version.clone(),
        loader_version: input.loader_version.clone(),
        ..environment
    };
    assert_eq!(
        assess(file.clone(), &environment, records).state,
        State::PotentialConflict
    );
    let environment = Environment {
        side: None,
        java_version: None,
        ..environment
    };
    assert_eq!(assess(file, &environment, records).state, State::Unknown);
}

#[test]
fn data_pack_does_not_require_loader_and_shader_pack_requires_client() {
    let subject = Subject::Project(project("pack"));
    let environment = Environment {
        game_version: GameVersion(key("1.20.1")),
        loader: Loader::Fabric,
        loader_version: None,
        java_version: None,
        side: Some(Side::Server),
    };
    let records = [Metadata {
        kind: Some(ContentKind::DataPack),
        game_versions: Some(vec![environment.game_version.clone()]),
        ..Default::default()
    }];
    assert_eq!(
        assess(subject.clone(), &environment, &records).state,
        State::CompatibleMetadata
    );
    let records = [Metadata {
        kind: Some(ContentKind::ShaderPack),
        ..records[0].clone()
    }];
    assert_eq!(
        assess(subject, &environment, &records).state,
        State::Incompatible
    );
}

#[test]
fn duplicate_mod_ids_point_to_both_selected_files() {
    let fixture = Fixture::new([details("a", "a1", 1, vec![]), details("b", "b1", 1, vec![])]);
    let mut input = inputs(&fixture);
    for records in input.metadata.values_mut() {
        records[0].mod_ids = Some(vec!["duplicate".into()]);
    }
    let result = run(&fixture, &[root("a", "a1"), root("b", "b1")], &input);
    let report = result.compatibility.unwrap();
    assert_eq!(report.state, State::Incompatible);
    assert!(
        matches!(&report.findings[0].issue.problem, Problem::DuplicateModId { nodes, .. } if nodes == &[0, 1])
    );
}

#[test]
#[ignore = "run separately in release mode for timing"]
fn measure_compatibility_overhead() {
    for size in [100, 500, 1000] {
        let fixture = Fixture::new((0..size).map(|index| {
            let id = format!("p{index}");
            let key = format!("v{index}");
            let children = [2 * index + 1, 2 * index + 2, 2 * index + 3]
                .into_iter()
                .filter(|child| *child < size)
                .map(|child| constraint(&key, &format!("p{child}"), "=1"))
                .collect();
            details(&id, &key, 1, children)
        }));
        let roots = [root("p0", "v0")];
        let input = inputs(&fixture);
        let mut baseline = Vec::new();
        let mut enhanced = Vec::new();
        let mut assessment = Vec::new();
        for _ in 0..21 {
            let start = WallClock::now();
            let base = resolve(&fixture, &roots, &[], ResolveLimits::default());
            baseline.push(start.elapsed().as_micros());
            let start = WallClock::now();
            let resolved = run(&fixture, &roots, &input);
            enhanced.push(start.elapsed().as_micros());
            assert_eq!(resolved.graph.nodes.len(), size);
            assert_eq!(resolved.stats.requests, base.stats.requests);
            assert_eq!(
                resolved.compatibility.unwrap().state,
                State::CompatibleMetadata
            );
            let env = Environment {
                game_version: resolved.game_version,
                loader: resolved.loader,
                loader_version: input.loader_version.clone(),
                java_version: input.java_version.clone(),
                side: input.side,
            };
            let start = WallClock::now();
            std::hint::black_box(crate::dependencies::compatibility::assess_graph(
                &resolved.graph,
                &env,
                &input,
            ));
            assessment.push(start.elapsed().as_micros());
        }
        for samples in [&mut baseline, &mut enhanced, &mut assessment] {
            samples[1..].sort_unstable();
        }
        println!(
            "nodes={size} baseline_us={}/{}/{} enhanced_us={}/{}/{} assessment_us={}/{}/{} network_us=0",
            baseline[0],
            baseline[10].midpoint(baseline[11]),
            baseline[19],
            enhanced[0],
            enhanced[10].midpoint(enhanced[11]),
            enhanced[19],
            assessment[0],
            assessment[10].midpoint(assessment[11]),
            assessment[19]
        );
    }
}
