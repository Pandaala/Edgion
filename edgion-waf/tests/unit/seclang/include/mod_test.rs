use std::fs;
use std::path::PathBuf;

use super::*;
use crate::seclang::{Phase, PhaseDefaults, RequestHead, RuntimeLimits, Transaction};

fn source_bundle<'a>(
    identity: &'a str,
    entrypoints: &'a [&'a str],
    rules: &'a [RuleBundleMember<'a>],
    phrase_assets: &'a [RuleBundleMember<'a>],
) -> RuleBundleSource<'a> {
    RuleBundleSource {
        identity,
        entrypoints,
        rules,
        phrase_assets,
    }
}

#[test]
fn bundles_compile_in_order_with_local_assets_and_nested_includes() {
    let first_rules = [
        RuleBundleMember {
            path: "main.conf",
            bytes: b"Include nested.conf\n",
        },
        RuleBundleMember {
            path: "nested.conf",
            bytes: b"SecRule REQUEST_URI \"@pmFromFile phrases.data\" \"id:1,phase:1,pass\"\n",
        },
    ];
    let second_rules = [RuleBundleMember {
        path: "main.conf",
        bytes: b"SecRule REQUEST_URI \"@pmFromFile phrases.data\" \"id:2,phase:1,pass\"\n",
    }];
    let first_assets = [RuleBundleMember {
        path: "phrases.data",
        bytes: b"alpha\n",
    }];
    let second_assets = [RuleBundleMember {
        path: "phrases.data",
        bytes: b"beta\n",
    }];
    let bundles = [
        source_bundle("first@a", &["main.conf"], &first_rules, &first_assets),
        source_bundle("second@b", &["main.conf"], &second_rules, &second_assets),
    ];
    let compiled = compile_rule_bundles(
        &bundles,
        "SecAction \"id:3,phase:2,pass\"\n",
        context(),
        FrontendLimits::default(),
    )
    .unwrap();
    assert_eq!(
        compiled
            .generation()
            .rule_units()
            .map(|unit| unit.id())
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    for (uri, expected) in [(b"/alpha".as_slice(), 1), (b"/beta".as_slice(), 2)] {
        let request = RequestHead::new(
            b"GET / HTTP/1.1",
            b"GET",
            uri,
            uri,
            b"HTTP/1.1",
            b"192.0.2.1",
            b"request-1",
            &[],
        );
        let mut transaction = Transaction::new(compiled.generation(), request, RuntimeLimits::default()).unwrap();
        let findings = transaction
            .execute_request_headers()
            .unwrap()
            .findings()
            .iter()
            .map(|finding| finding.rule_id())
            .collect::<Vec<_>>();
        assert_eq!(findings, [expected]);
    }
}

#[test]
fn bundle_rejects_paths_missing_assets_and_duplicate_ids() {
    let bad_rules = [RuleBundleMember {
        path: "../escape.conf",
        bytes: b"",
    }];
    assert!(matches!(
        compile_rule_bundles(
            &[source_bundle("bad", &["../escape.conf"], &bad_rules, &[])],
            "",
            context(),
            FrontendLimits::default()
        ),
        Err(FrontendError::RuleBundle(RuleBundleError::Path))
    ));

    let missing_rules = [RuleBundleMember {
        path: "main.conf",
        bytes: b"SecRule ARGS \"@pmFromFile missing.data\" \"id:1,phase:2,pass\"\n",
    }];
    assert!(matches!(
        compile_rule_bundles(
            &[source_bundle("missing", &["main.conf"], &missing_rules, &[])],
            "",
            context(),
            FrontendLimits::default()
        ),
        Err(FrontendError::Compiler(CompilerError::AssetSource {
            failure: PhraseAssetFailure::NotFound,
            ..
        }))
    ));

    let duplicate_rules = [RuleBundleMember {
        path: "main.conf",
        bytes: b"SecAction \"id:1,phase:2,pass\"\n",
    }];
    assert!(compile_rule_bundles(
        &[
            source_bundle("first", &["main.conf"], &duplicate_rules, &[]),
            source_bundle("second", &["main.conf"], &duplicate_rules, &[])
        ],
        "",
        context(),
        FrontendLimits::default()
    )
    .is_err());
}

#[test]
fn bundle_rejects_cross_bundle_include_and_compiler_limits() {
    let first_rules = [RuleBundleMember {
        path: "main.conf",
        bytes: b"Include other.conf\n",
    }];
    let second_rules = [RuleBundleMember {
        path: "other.conf",
        bytes: b"SecAction \"id:1,phase:2,pass\"\n",
    }];
    let bundles = [
        source_bundle("first", &["main.conf"], &first_rules, &[]),
        source_bundle("second", &["other.conf"], &second_rules, &[]),
    ];
    assert!(matches!(
        compile_rule_bundles(&bundles, "", context(), FrontendLimits::default()),
        Err(FrontendError::Include(IncludeError::Source {
            failure: IncludeFailure::Denied,
            ..
        }))
    ));

    let small = FrontendLimits {
        includes: IncludeLimits {
            max_source_bytes: 8,
            ..IncludeLimits::default()
        },
        ..FrontendLimits::default()
    };
    assert!(matches!(
        compile_rule_bundles(&bundles, "", context(), small),
        Err(FrontendError::RuleBundle(RuleBundleError::Limit))
    ));
}

#[test]
fn inline_rules_cannot_include_or_load_bundle_assets() {
    let rules = [RuleBundleMember {
        path: "main.conf",
        bytes: b"SecAction \"id:1,phase:1,pass\"\n",
    }];
    let assets = [RuleBundleMember {
        path: "phrases.data",
        bytes: b"alpha\n",
    }];
    let bundles = [source_bundle("first", &["main.conf"], &rules, &assets)];
    assert!(matches!(
        compile_rule_bundles(&bundles, "Include 0:main.conf\n", context(), FrontendLimits::default()),
        Err(FrontendError::Include(IncludeError::Source {
            failure: IncludeFailure::Denied,
            ..
        }))
    ));
    assert!(matches!(
        compile_rule_bundles(
            &bundles,
            "SecRule REQUEST_URI \"@pmFromFile phrases.data\" \"id:2,phase:1,pass\"\n",
            context(),
            FrontendLimits::default()
        ),
        Err(FrontendError::Compiler(CompilerError::AssetSource {
            failure: PhraseAssetFailure::Denied,
            ..
        }))
    ));
}

#[test]
fn bundle_rejects_unsupported_rule_in_complete_generation() {
    let rules = [RuleBundleMember {
        path: "main.conf",
        bytes: b"SecRule RESPONSE_BODY \"@contains private\" \"id:1,phase:4,pass\"\n",
    }];
    let bundles = [source_bundle("unsupported", &["main.conf"], &rules, &[])];
    assert!(matches!(
        compile_rule_bundles(&bundles, "", context(), FrontendLimits::default()),
        Err(FrontendError::Validation(
            SemanticValidationError::UnavailableCapability { .. }
        ))
    ));
}

type FixtureSource = (&'static str, &'static [u8]);
type FixtureEntry = (&'static str, Vec<FixtureSource>);

struct FixtureResolver {
    entries: Vec<FixtureEntry>,
    calls: usize,
    fail: Option<IncludeFailure>,
    ignore_sink_errors: bool,
}

impl IncludeSource for FixtureResolver {
    fn load(&mut self, request: IncludeRequest<'_>, sink: &mut IncludeSink<'_>) -> Result<(), IncludeFailure> {
        self.calls += 1;
        assert!(!format!("{request:?}").contains(request.reference()));
        if let Some(failure) = self.fail {
            return Err(failure);
        }
        let Some((_, sources)) = self
            .entries
            .iter()
            .find(|(reference, _)| *reference == request.reference())
        else {
            return Err(IncludeFailure::NotFound);
        };
        for (identity, bytes) in sources {
            let result = sink.push_source(identity, bytes);
            if !self.ignore_sink_errors {
                result.map_err(|_| IncludeFailure::Other)?;
            }
        }
        Ok(())
    }
}

fn resolver(entries: Vec<FixtureEntry>) -> FixtureResolver {
    FixtureResolver {
        entries,
        calls: 0,
        fail: None,
        ignore_sink_errors: false,
    }
}

fn context() -> SemanticValidationContext {
    let defaults = [
        Phase::RequestHeaders,
        Phase::RequestBody,
        Phase::ResponseHeaders,
        Phase::ResponseBody,
        Phase::Logging,
    ]
    .map(|phase| PhaseDefaults::pass(phase, true, true));
    SemanticValidationContext::try_new(Some(Phase::RequestBody), &defaults).unwrap()
}

#[test]
fn include_expansion_preserves_depth_first_multi_source_rule_order() {
    let root = concat!(
        "SecRule ARGS \"@eq 1\" \"id:1,phase:2,pass\"\n",
        "Include 'bundle' # expansion\n",
        "SecRule ARGS \"@eq 5\" \"id:5,phase:2,pass\"\n",
    );
    let mut includes = resolver(vec![
        (
            "bundle",
            vec![
                (
                    "a.conf",
                    b"SecRule ARGS \"@eq 2\" \"id:2,phase:2,pass\"\nInclude nested\n",
                ),
                ("b.conf", b"SecRule ARGS \"@eq 4\" \"id:4,phase:2,pass\"\n"),
            ],
        ),
        (
            "nested",
            vec![("nested.conf", b"SecRule ARGS \"@eq 3\" \"id:3,phase:2,pass\"\n")],
        ),
    ]);
    let bundle = compile_with_includes(
        "root.conf",
        root.as_bytes(),
        &mut includes,
        None,
        context(),
        FrontendLimits::default(),
    )
    .unwrap();
    assert_eq!(
        bundle
            .generation()
            .rule_units()
            .map(|unit| unit.id())
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 5]
    );
    assert_eq!(includes.calls, 2);
    assert_eq!(
        bundle.compatibility().include_metrics(),
        IncludeMetrics {
            source_count: 3,
            source_bytes: 138,
            expanded_bytes: 205,
            maximum_depth: 2,
        }
    );
    assert!(bundle.compatibility().is_supported());
}

#[test]
fn optional_missing_include_is_empty_but_required_missing_is_an_error() {
    let mut optional = resolver(Vec::new());
    let report = inspect_compatibility(
        "root",
        b"IncludeOptional missing\nSecAction \"id:1,phase:2,pass\"\n",
        &mut optional,
        FrontendLimits::default(),
    )
    .unwrap();
    assert_eq!(report.rule_count(), 1);
    let mut required = resolver(Vec::new());
    assert!(matches!(
        inspect_compatibility("root", b"Include missing\n", &mut required, FrontendLimits::default(),),
        Err(FrontendError::Include(IncludeError::Source {
            failure: IncludeFailure::NotFound,
            ..
        }))
    ));
}

#[test]
fn include_cycles_depth_count_and_identity_work_are_bounded() {
    let mut cycle = resolver(vec![
        ("a", vec![("a.conf", b"Include b\n")]),
        ("b", vec![("b.conf", b"Include a\n")]),
    ]);
    assert!(matches!(
        inspect_compatibility("root", b"Include a\n", &mut cycle, FrontendLimits::default(),),
        Err(FrontendError::Include(IncludeError::Cycle { depth: 3 }))
    ));

    let mut depth = resolver(vec![
        ("a", vec![("a.conf", b"Include b\n")]),
        ("b", vec![("b.conf", b"SecAction \"id:1,phase:2,pass\"\n")]),
    ]);
    assert!(matches!(
        inspect_compatibility(
            "root",
            b"Include a\n",
            &mut depth,
            FrontendLimits {
                includes: IncludeLimits {
                    max_depth: 1,
                    ..IncludeLimits::default()
                },
                ..FrontendLimits::default()
            },
        ),
        Err(FrontendError::Include(IncludeError::DepthLimit { actual: 2, limit: 1 }))
    ));

    let mut count = resolver(vec![("many", vec![("a.conf", b""), ("b.conf", b"")])]);
    assert!(matches!(
        inspect_compatibility(
            "root",
            b"Include many\n",
            &mut count,
            FrontendLimits {
                includes: IncludeLimits {
                    max_sources: 1,
                    ..IncludeLimits::default()
                },
                ..FrontendLimits::default()
            },
        ),
        Err(FrontendError::Include(IncludeError::Sink {
            error: IncludeSinkError::SourceLimit { limit: 1 },
            ..
        }))
    ));

    let mut identity = resolver(vec![("a", vec![("child", b"")])]);
    assert!(matches!(
        inspect_compatibility(
            "root",
            b"Include a\n",
            &mut identity,
            FrontendLimits {
                includes: IncludeLimits {
                    max_identity_comparison_bytes: 0,
                    ..IncludeLimits::default()
                },
                ..FrontendLimits::default()
            },
        ),
        Err(FrontendError::Include(IncludeError::IdentityComparisonLimit {
            limit: 0
        }))
    ));
}

#[test]
fn include_source_and_expanded_byte_limits_are_exact() {
    let child = b"SecAction \"id:1,phase:2,pass\"\n";
    let mut exact = resolver(vec![("child", vec![("child.conf", child)])]);
    inspect_compatibility(
        "root",
        b"Include child\n",
        &mut exact,
        FrontendLimits {
            includes: IncludeLimits {
                max_source_bytes: child.len(),
                max_expanded_bytes: child.len(),
                ..IncludeLimits::default()
            },
            ..FrontendLimits::default()
        },
    )
    .unwrap();
    let mut excess = resolver(vec![("child", vec![("child.conf", child)])]);
    assert!(matches!(
        inspect_compatibility(
            "root",
            b"Include child\n",
            &mut excess,
            FrontendLimits {
                includes: IncludeLimits {
                    max_source_bytes: child.len() - 1,
                    ..IncludeLimits::default()
                },
                ..FrontendLimits::default()
            },
        ),
        Err(FrontendError::Include(IncludeError::Sink {
            error: IncludeSinkError::SourceByteLimit { .. },
            ..
        }))
    ));

    let mut expanded = resolver(vec![("child", vec![("child.conf", child)])]);
    assert!(matches!(
        inspect_compatibility(
            "root",
            b"Include child\n",
            &mut expanded,
            FrontendLimits {
                includes: IncludeLimits {
                    max_source_bytes: child.len(),
                    max_expanded_bytes: child.len() - 1,
                    ..IncludeLimits::default()
                },
                ..FrontendLimits::default()
            },
        ),
        Err(FrontendError::Include(IncludeError::Sink {
            error: IncludeSinkError::AggregateByteLimit { .. },
            ..
        }))
    ));
}

#[test]
fn multi_source_boundaries_insert_one_separator_when_needed() {
    let mut includes = resolver(vec![(
        "bundle",
        vec![
            ("a.conf", b"SecAction \"id:1,phase:2,pass\""),
            ("b.conf", b"SecAction \"id:2,phase:2,pass\""),
        ],
    )]);
    let bundle = compile_with_includes(
        "root",
        b"Include bundle\n",
        &mut includes,
        None,
        context(),
        FrontendLimits::default(),
    )
    .unwrap();
    assert_eq!(
        bundle
            .generation()
            .rule_units()
            .map(|unit| unit.id())
            .collect::<Vec<_>>(),
        [1, 2]
    );
}

#[test]
fn sticky_sink_failure_precedes_provider_failure_and_redacts_names() {
    let mut includes = FixtureResolver {
        entries: vec![(
            "private-reference",
            vec![(
                "private-identity",
                b"this included source is deliberately larger than the root source",
            )],
        )],
        calls: 0,
        fail: None,
        ignore_sink_errors: true,
    };
    let error = inspect_compatibility(
        "private-root",
        b"Include private-reference\n",
        &mut includes,
        FrontendLimits {
            includes: IncludeLimits {
                max_source_bytes: 26,
                ..IncludeLimits::default()
            },
            ..FrontendLimits::default()
        },
    )
    .unwrap_err();
    let rendered = format!("{error:?} {error}");
    assert!(
        matches!(
            &error,
            FrontendError::Include(IncludeError::Sink {
                error: IncludeSinkError::SourceByteLimit { .. },
                ..
            })
        ),
        "{error:?}"
    );
    assert!(!rendered.contains("private"));
}

#[test]
fn compatibility_report_is_bounded_and_compilation_remains_fail_closed() {
    let source = concat!(
        "SecRule RESPONSE_BODY \"@rx private-pattern\" \"id:1,phase:4,pass\"\n",
        "SecRule RESPONSE_BODY \"@rx another-pattern\" \"id:2,phase:4,pass\"\n",
    );
    let mut inspect_resolver = resolver(Vec::new());
    let report = inspect_compatibility(
        "private-root",
        source.as_bytes(),
        &mut inspect_resolver,
        FrontendLimits {
            compatibility: CompatibilityLimits {
                max_findings: 1,
                max_rule_summaries: 1,
            },
            ..FrontendLimits::default()
        },
    )
    .unwrap();
    assert!(!report.is_supported());
    assert_eq!(report.unavailable_count(UnavailableCapability::FullResponseBody), 2);
    assert_eq!(report.findings().len(), 1);
    assert_eq!(report.omitted_findings(), 1);
    assert_eq!(report.rule_summaries().len(), 1);
    assert_eq!(report.omitted_rule_summaries(), 1);
    let rendered = format!("{report:?}");
    assert!(!rendered.contains("private-pattern"));
    assert!(!rendered.contains("private-root"));

    let mut compile_resolver = resolver(Vec::new());
    assert!(matches!(
        compile_with_includes(
            "private-root",
            source.as_bytes(),
            &mut compile_resolver,
            None,
            context(),
            FrontendLimits::default(),
        ),
        Err(FrontendError::Validation(
            SemanticValidationError::UnavailableCapability { .. }
        ))
    ));

    let mut profile_resolver = resolver(Vec::new());
    assert!(matches!(
        compile_executable_profile_with_includes(
            "private-root",
            source.as_bytes(),
            &mut profile_resolver,
            None,
            context(),
            FrontendLimits {
                compatibility: CompatibilityLimits {
                    max_rule_summaries: 1,
                    ..CompatibilityLimits::default()
                },
                ..FrontendLimits::default()
            },
        ),
        Err(FrontendError::Compatibility(CompatibilityError::RuleSummaryLimit {
            limit: 1
        }))
    ));
}

#[test]
fn requirement_discharge_is_location_keyed_across_compilation_stages() {
    let source = concat!(
        "SecRule REQUEST_URI \"@rx grouped\" \"id:1,phase:1,pass\"\n",
        "SecRule REQUEST_URI \"@rx (captured)\" \"id:2,phase:1,pass,capture\"\n",
    );
    let mut includes = resolver(Vec::new());
    let bundle = compile_with_includes(
        "requirements",
        source.as_bytes(),
        &mut includes,
        None,
        context(),
        FrontendLimits::default(),
    )
    .unwrap();

    assert_eq!(
        bundle
            .generation()
            .rule_units()
            .map(|unit| unit.id())
            .collect::<Vec<_>>(),
        [1, 2]
    );
}

#[test]
fn executable_profile_is_explicit_attributed_and_cannot_weaken_strict_compilation() {
    let source = concat!(
        "SecRule REQUEST_URI \"@contains allowed\" \"id:1,phase:1,pass\"\n",
        "SecRule RESPONSE_BODY \"@contains private\" \"id:2,phase:4,pass\"\n",
        "SecRule ARGS \"@detectSQLi\" \"id:3,phase:2,pass\"\n",
        "SecAction \"id:4,phase:1,pass,ctl:auditEngine=Off\"\n",
        "SecAction \"id:5,phase:1,pass,initcol:global=global\"\n",
    );
    let mut strict_includes = resolver(Vec::new());
    assert!(matches!(
        compile_with_includes(
            "profile",
            source.as_bytes(),
            &mut strict_includes,
            None,
            context(),
            FrontendLimits::default(),
        ),
        Err(FrontendError::Validation(
            SemanticValidationError::UnavailableCapability { .. }
        ))
    ));

    let mut profile_includes = resolver(Vec::new());
    let bundle = compile_executable_profile_with_includes(
        "profile",
        source.as_bytes(),
        &mut profile_includes,
        None,
        context(),
        FrontendLimits::default(),
    )
    .unwrap();
    assert_eq!(
        bundle
            .generation()
            .rule_units()
            .map(|unit| unit.id())
            .collect::<Vec<_>>(),
        [1, 3]
    );
    assert_eq!(
        (
            bundle.compatibility().rule_unit_count(),
            bundle.compatibility().unavailable_rule_unit_count(),
            bundle.compatibility().locally_executable_rule_unit_count(),
        ),
        (5, 3, 2)
    );
    assert_eq!(
        bundle
            .compatibility()
            .rule_summaries()
            .map(CompatibilityRuleSummary::rule_id)
            .collect::<Vec<_>>(),
        [2, 4, 5]
    );
}

#[test]
fn malformed_include_and_continued_text_do_not_escape_the_parser_contract() {
    let mut malformed = resolver(Vec::new());
    assert!(matches!(
        inspect_compatibility(
            "root",
            b"Include 'unterminated\n",
            &mut malformed,
            FrontendLimits::default(),
        ),
        Err(FrontendError::Include(IncludeError::Syntax { line: 1 }))
    ));

    let mut continued = resolver(Vec::new());
    let error = inspect_compatibility(
        "root",
        b"SecAction \"id:1,phase:2,pass\" \\\nInclude should-not-load\n",
        &mut continued,
        FrontendLimits::default(),
    )
    .unwrap_err();
    assert_eq!(continued.calls, 0);
    assert!(matches!(error, FrontendError::Syntax(_) | FrontendError::Semantic(_)));
}

#[test]
fn pinned_crs_compatibility_report_matches_the_frozen_inventory() {
    let Some(root) = std::env::var_os("EDGION_WAF_CRS_RULES_DIR") else {
        return;
    };
    struct OwnedResolver {
        entries: Vec<(String, Vec<u8>)>,
    }
    impl IncludeSource for OwnedResolver {
        fn load(&mut self, request: IncludeRequest<'_>, sink: &mut IncludeSink<'_>) -> Result<(), IncludeFailure> {
            let Some((identity, bytes)) = self
                .entries
                .iter()
                .find(|(identity, _)| identity == request.reference())
            else {
                return Err(IncludeFailure::NotFound);
            };
            sink.push_source(identity, bytes).map_err(|_| IncludeFailure::Other)
        }
    }
    struct OwnedAssets {
        root: PathBuf,
    }
    impl PhraseAssetSource for OwnedAssets {
        fn load(
            &mut self,
            request: PhraseAssetRequest<'_>,
            sink: &mut PhraseAssetSink<'_>,
        ) -> Result<(), PhraseAssetFailure> {
            let handle = PathBuf::from(request.handle());
            if handle.components().count() != 1 {
                return Err(PhraseAssetFailure::Denied);
            }
            let bytes = fs::read(self.root.join(handle)).map_err(|_| PhraseAssetFailure::NotFound)?;
            sink.extend_from_slice(&bytes).map_err(|_| PhraseAssetFailure::Other)
        }
    }

    let root = PathBuf::from(root);
    let mut paths = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "conf"))
        .collect::<Vec<_>>();
    paths.sort();
    let mut include_root = String::new();
    let mut entries = Vec::new();
    for path in paths {
        let identity = path.strip_prefix(&root).unwrap().to_string_lossy().into_owned();
        include_root.push_str("Include '");
        include_root.push_str(&identity);
        include_root.push_str("'\n");
        entries.push((identity, fs::read(path).unwrap()));
    }
    let mut includes = OwnedResolver {
        entries: entries.clone(),
    };
    let report = inspect_compatibility(
        "crs-rules",
        include_root.as_bytes(),
        &mut includes,
        FrontendLimits::default(),
    )
    .unwrap();
    assert_eq!(
        [
            report.unavailable_count(UnavailableCapability::FullResponseBody),
            report.unavailable_count(UnavailableCapability::Ctl),
            report.unavailable_count(UnavailableCapability::InitCol),
        ],
        [59, 18, 2]
    );
    assert_eq!(report.findings().len(), 79);
    assert_eq!(report.omitted_findings(), 0);
    assert_eq!(
        (
            report.rule_unit_count(),
            report.unavailable_rule_unit_count(),
            report.locally_executable_rule_unit_count(),
            report.unattributed_findings(),
        ),
        (627, 68, 559, 0)
    );
    let unavailable_rule_counts = [
        UnavailableCapability::FullResponseBody,
        UnavailableCapability::Ctl,
        UnavailableCapability::InitCol,
    ]
    .map(|capability| {
        report
            .findings()
            .filter(|finding| finding.capability() == capability)
            .filter_map(CompatibilityFinding::rule_id)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    });
    assert_eq!(unavailable_rule_counts, [59, 8, 1]);
    assert_eq!(report.rule_summaries().len(), 68);
    assert_eq!(report.omitted_rule_summaries(), 0);
    for summary in report.rule_summaries() {
        assert!([
            UnavailableCapability::FullResponseBody,
            UnavailableCapability::Ctl,
            UnavailableCapability::InitCol,
        ]
        .into_iter()
        .any(|capability| summary.has_capability(capability)));
    }
    assert!(!report.is_supported());

    let mut includes = OwnedResolver { entries };
    let mut assets = OwnedAssets { root: root.clone() };
    let profile = compile_executable_profile_with_includes(
        "crs-rules",
        include_root.as_bytes(),
        &mut includes,
        Some(&mut assets),
        context(),
        FrontendLimits::default(),
    )
    .unwrap();
    assert_eq!(profile.generation().rule_unit_count(), 559);
    assert_eq!(profile.compatibility(), &report);
}

const OVERSIZED_INVALID_RULES: &[RuleBundleMember<'static>] = &[RuleBundleMember {
    path: "main.conf",
    bytes: b"SecRule REQUEST_URI\n",
}];

/// A peak limit that admits the pre-scan selection charges but not the scanned source.
fn peak_limit_below_scanned_source(
    bundles: &[RuleBundleSource<'_>],
    selection: &crate::seclang::PreparedWafRuleSelection,
) -> usize {
    let limits = FrontendLimits::default();
    let expanded = prepare_rule_bundles(bundles, "", limits).unwrap();
    let source = scan_source("bundle-root", &expanded.bytes, limits.source).unwrap();
    assert!(source.charged_bytes() > 0);
    selection.owned_bytes() + expanded_owned_bytes(&expanded).unwrap() + source.charged_bytes() - 1
}

#[test]
fn selection_path_checks_the_peak_after_scanning_before_syntax() {
    let bundles = [source_bundle("oversized", &["main.conf"], OVERSIZED_INVALID_RULES, &[])];
    let selection = serde_json::from_str::<crate::seclang::WafRuleSelection>(r#"{"include":true}"#)
        .unwrap()
        .prepare()
        .unwrap();
    let tight = peak_limit_below_scanned_source(&bundles, &selection);
    let run = |peak: usize| {
        let mut limits = FrontendLimits::default();
        limits.compiler.max_compilation_peak_bytes = peak;
        compile_rule_bundles_with_selection(
            &bundles,
            "",
            context(),
            limits,
            &selection,
            0,
            |_, _| Ok::<(), WafSelectionCompileError<()>>(()),
            None,
        )
    };
    assert!(matches!(
        run(tight),
        Err(WafSelectionCompileError::Frontend(FrontendError::Compiler(
            CompilerError::PeakByteLimit { .. }
        )))
    ));
    // One more byte admits the scanned source, so the syntax error surfaces next.
    assert!(matches!(
        run(tight + 1),
        Err(WafSelectionCompileError::Frontend(FrontendError::Syntax(_)))
    ));
}

#[test]
fn non_selection_path_reports_the_syntax_error_under_the_same_peak_limit() {
    let bundles = [source_bundle("oversized", &["main.conf"], OVERSIZED_INVALID_RULES, &[])];
    let selection = serde_json::from_str::<crate::seclang::WafRuleSelection>(r#"{"include":true}"#)
        .unwrap()
        .prepare()
        .unwrap();
    let mut limits = FrontendLimits::default();
    limits.compiler.max_compilation_peak_bytes = peak_limit_below_scanned_source(&bundles, &selection);
    assert!(matches!(
        compile_rule_bundles(&bundles, "", context(), limits),
        Err(FrontendError::Syntax(_))
    ));
}

/// Equal-length bundle paths that share a long prefix: the worst case for a
/// byte-wise path comparison. Short enough that the `index:path` include
/// identity stays within the identity byte limit.
fn long_member_paths(count: usize) -> Vec<String> {
    let prefix = "a".repeat(DEFAULT_MAX_INCLUDE_IDENTITY_BYTES - 16);
    (0..count).map(|index| format!("{prefix}{index:06}")).collect()
}

fn comparison_limits(max_identity_comparison_bytes: usize) -> FrontendLimits {
    FrontendLimits {
        includes: IncludeLimits {
            max_identity_comparison_bytes,
            ..IncludeLimits::default()
        },
        ..FrontendLimits::default()
    }
}

#[test]
fn bundle_member_count_is_checked_before_member_validation() {
    // The duplicate would be discovered by the member scan; the count guard must
    // reject the over-cap bundle before that scan runs.
    let rules = [
        RuleBundleMember {
            path: "main.conf",
            bytes: b"SecAction \"id:1,phase:1,pass\"\n",
        },
        RuleBundleMember {
            path: "other.conf",
            bytes: b"",
        },
        RuleBundleMember {
            path: "main.conf",
            bytes: b"",
        },
    ];
    let bundles = [source_bundle("first", &["main.conf"], &rules, &[])];
    let limits = FrontendLimits {
        includes: IncludeLimits {
            max_sources: 2,
            ..IncludeLimits::default()
        },
        ..FrontendLimits::default()
    };
    assert!(matches!(
        compile_rule_bundles(&bundles, "", context(), limits),
        Err(FrontendError::RuleBundle(RuleBundleError::Limit))
    ));
}

#[test]
fn bundle_member_dedupe_comparisons_are_charged() {
    let paths = long_member_paths(64);
    let mut rules = vec![RuleBundleMember {
        path: &paths[0],
        bytes: b"SecAction \"id:1,phase:1,pass\"\n",
    }];
    rules.extend(paths[1..].iter().map(|path| RuleBundleMember { path, bytes: b"" }));
    let entrypoints = [paths[0].as_str()];
    let bundles = [source_bundle("first", &entrypoints, &rules, &[])];
    compile_rule_bundles(&bundles, "", context(), FrontendLimits::default()).unwrap();
    let limit = 64 * DEFAULT_MAX_INCLUDE_IDENTITY_BYTES;
    assert!(matches!(
        compile_rule_bundles(&bundles, "", context(), comparison_limits(limit)),
        Err(FrontendError::Include(IncludeError::IdentityComparisonLimit { limit: reported }))
            if reported == limit
    ));
}

#[test]
fn bundle_include_lookups_are_charged() {
    let paths = long_member_paths(4);
    let include = format!("Include {}\n", paths[3]);
    let entry = include.repeat(200);
    let rules = [
        RuleBundleMember {
            path: &paths[0],
            bytes: entry.as_bytes(),
        },
        RuleBundleMember {
            path: &paths[1],
            bytes: b"",
        },
        RuleBundleMember {
            path: &paths[2],
            bytes: b"",
        },
        RuleBundleMember {
            path: &paths[3],
            bytes: b"# empty\n",
        },
    ];
    let entrypoints = [paths[0].as_str()];
    let bundles = [source_bundle("first", &entrypoints, &rules, &[])];
    // Dedupe of four members fits; 200 lookups that each compare four
    // equal-length paths do not.
    let limit = 1024 * 1024;
    compile_rule_bundles(&bundles, "", context(), comparison_limits(limit * 4)).unwrap();
    assert!(matches!(
        compile_rule_bundles(&bundles, "", context(), comparison_limits(limit)),
        Err(FrontendError::Include(IncludeError::IdentityComparisonLimit { limit: reported }))
            if reported == limit
    ));
}

#[test]
fn bundle_asset_lookups_are_charged() {
    let paths = long_member_paths(4);
    let rule_text = (0..200)
        .map(|id| {
            format!(
                "SecRule REQUEST_URI \"@pmFromFile {}\" \"id:{},phase:1,pass\"\n",
                paths[3],
                id + 1
            )
        })
        .collect::<String>();
    let rules = [RuleBundleMember {
        path: "main.conf",
        bytes: rule_text.as_bytes(),
    }];
    let assets = paths
        .iter()
        .map(|path| RuleBundleMember {
            path,
            bytes: b"alpha\n",
        })
        .collect::<Vec<_>>();
    let bundles = [source_bundle("first", &["main.conf"], &rules, &assets)];
    let limit = 1024 * 1024;
    compile_rule_bundles(&bundles, "", context(), comparison_limits(limit * 4)).unwrap();
    assert!(matches!(
        compile_rule_bundles(&bundles, "", context(), comparison_limits(limit)),
        Err(FrontendError::Include(IncludeError::IdentityComparisonLimit { limit: reported }))
            if reported == limit
    ));
}

#[test]
fn bundle_at_member_cap_with_short_paths_compiles_under_default_limits() {
    let paths = (0..DEFAULT_MAX_INCLUDE_SOURCES)
        .map(|index| format!("rules/r{index:04}.conf"))
        .collect::<Vec<_>>();
    let mut rules = vec![RuleBundleMember {
        path: &paths[0],
        bytes: b"SecAction \"id:1,phase:1,pass\"\n",
    }];
    rules.extend(paths[1..].iter().map(|path| RuleBundleMember { path, bytes: b"" }));
    let entrypoints = [paths[0].as_str()];
    let bundles = [source_bundle("first", &entrypoints, &rules, &[])];
    compile_rule_bundles(&bundles, "", context(), FrontendLimits::default()).unwrap();
}
