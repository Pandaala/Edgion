use super::super::PathRadixBuilder;
use super::PathMatchKind;

fn ext_has(results: &[(u32, PathMatchKind)], val: u32, kind: PathMatchKind) -> bool {
    results.iter().any(|&(v, k)| v == val && k == kind)
}

#[test]
fn escaped_segments_preserve_the_complete_path() {
    for (pattern, request) in [
        ("/::literal/test", "/:literal/test"),
        ("/api/::literal/test", "/api/:literal/test"),
        ("/api/::first/::second/:id/tail", "/api/:first/:second/value/tail"),
        ("/:tenant/::literal/test", "/customer/:literal/test"),
        ("/::literal/:id", "/:literal/value"),
    ] {
        for reversed in [false, true] {
            let mut routes = [(pattern, 1), ("/test", 2), ("/api", 3)];
            if reversed {
                routes.reverse();
            }
            let mut builder = PathRadixBuilder::new();
            for (path, value) in routes {
                builder.insert(path, value).unwrap();
            }
            let tree = builder.freeze().unwrap();
            assert!(
                ext_has(&tree.match_all_ext(request), 1, PathMatchKind::FullyConsumed),
                "{pattern}"
            );
            assert!(ext_has(
                &tree.match_all_ext(&format!("{request}/child")),
                1,
                PathMatchKind::SegmentBoundary
            ));
            assert_eq!(
                tree.match_all_ext("/test").as_slice(),
                &[(2, PathMatchKind::FullyConsumed)],
                "{pattern}"
            );
            assert!(
                !tree.match_all_ext("/value").iter().any(|&(value, _)| value == 1),
                "{pattern}"
            );
        }
    }
}

#[test]
fn distinct_escaped_prefixes_keep_all_terminal_values() {
    for reversed in [false, true] {
        let mut ids: Vec<usize> = (1..=256).collect();
        if reversed {
            ids.reverse();
        }
        let mut builder = PathRadixBuilder::new();
        for id in ids {
            builder.insert(&format!("/::prefix{id}/:name{id}/tail"), id).unwrap();
        }
        let tree = builder.freeze().unwrap();
        for id in 1..=256 {
            assert_eq!(
                tree.match_all_ext(&format!("/:prefix{id}/value/tail")).as_slice(),
                &[(id, PathMatchKind::FullyConsumed)]
            );
        }
        assert!(tree.match_all_ext("/value/tail").is_empty());
    }
}

#[test]
fn test_ext_fully_consumed() {
    let mut builder = PathRadixBuilder::new();
    builder.insert("/api", 1).unwrap();
    let tree = builder.freeze().unwrap();

    let results = tree.match_all_ext("/api");
    assert!(ext_has(&results, 1, PathMatchKind::FullyConsumed));
}

#[test]
fn test_ext_segment_boundary() {
    let mut builder = PathRadixBuilder::new();
    builder.insert("/api", 1).unwrap();
    let tree = builder.freeze().unwrap();

    let results = tree.match_all_ext("/api/users");
    assert!(ext_has(&results, 1, PathMatchKind::SegmentBoundary));
}

#[test]
fn test_ext_partial_segment() {
    let mut builder = PathRadixBuilder::new();
    builder.insert("/v2", 1).unwrap();
    let tree = builder.freeze().unwrap();

    let results = tree.match_all_ext("/v2example");
    assert!(ext_has(&results, 1, PathMatchKind::PartialSegment));
}

#[test]
fn test_ext_root_prefix_matches_everything() {
    let mut builder = PathRadixBuilder::new();
    builder.insert("/", 1).unwrap();
    let tree = builder.freeze().unwrap();

    let r = tree.match_all_ext("/");
    assert!(ext_has(&r, 1, PathMatchKind::FullyConsumed));

    let r = tree.match_all_ext("/anything");
    assert!(ext_has(&r, 1, PathMatchKind::SegmentBoundary));

    let r = tree.match_all_ext("/a/b/c");
    assert!(ext_has(&r, 1, PathMatchKind::SegmentBoundary));
}

#[test]
fn test_ext_exact_and_prefix_same_path() {
    let mut builder = PathRadixBuilder::new();
    builder.insert("/api", 1).unwrap();
    builder.insert("/api/users", 2).unwrap();
    let tree = builder.freeze().unwrap();

    let r = tree.match_all_ext("/api");
    assert!(ext_has(&r, 1, PathMatchKind::FullyConsumed));
    assert!(!r.iter().any(|&(v, _)| v == 2));

    let r = tree.match_all_ext("/api/users");
    assert!(ext_has(&r, 1, PathMatchKind::SegmentBoundary));
    assert!(ext_has(&r, 2, PathMatchKind::FullyConsumed));

    let r = tree.match_all_ext("/api/users/123");
    assert!(ext_has(&r, 1, PathMatchKind::SegmentBoundary));
    assert!(ext_has(&r, 2, PathMatchKind::SegmentBoundary));
}

#[test]
fn test_ext_param_routes() {
    let mut builder = PathRadixBuilder::new();
    builder.insert("/users/:id", 1).unwrap();
    builder.insert("/users/:id/profile", 2).unwrap();
    let tree = builder.freeze().unwrap();

    let r = tree.match_all_ext("/users/123");
    assert!(ext_has(&r, 1, PathMatchKind::FullyConsumed));

    let r = tree.match_all_ext("/users/123/profile");
    assert!(ext_has(&r, 1, PathMatchKind::SegmentBoundary));
    assert!(ext_has(&r, 2, PathMatchKind::FullyConsumed));

    let r = tree.match_all_ext("/users/123/settings");
    assert!(ext_has(&r, 1, PathMatchKind::SegmentBoundary));
    assert!(!r.iter().any(|&(v, _)| v == 2));
}

#[test]
fn test_ext_no_match() {
    let mut builder = PathRadixBuilder::new();
    builder.insert("/api", 1).unwrap();
    let tree = builder.freeze().unwrap();

    let r = tree.match_all_ext("/home");
    assert!(r.is_empty());
}

#[test]
fn test_ext_multi_segment_boundary() {
    let mut builder = PathRadixBuilder::new();
    builder.insert("/api/v1", 1).unwrap();
    let tree = builder.freeze().unwrap();

    assert!(ext_has(&tree.match_all_ext("/api/v1"), 1, PathMatchKind::FullyConsumed));
    assert!(ext_has(
        &tree.match_all_ext("/api/v1/users"),
        1,
        PathMatchKind::SegmentBoundary
    ));
    assert!(ext_has(
        &tree.match_all_ext("/api/v1beta"),
        1,
        PathMatchKind::PartialSegment
    ));
}

#[test]
fn test_match_all_static_routes() {
    let mut builder = PathRadixBuilder::new();
    builder.insert("/health", 1).unwrap();
    builder.insert("/echo", 2).unwrap();
    builder.insert("/api/v1/users", 3).unwrap();
    let tree = builder.freeze().unwrap();

    // Test static route matching
    let results = tree.match_all("/health");
    assert!(results.contains(&1), "Should match /health");

    let results = tree.match_all("/echo");
    assert!(results.contains(&2), "Should match /echo");

    let results = tree.match_all("/api/v1/users");
    assert!(results.contains(&3), "Should match /api/v1/users");

    // Test non-matching path
    let results = tree.match_all("/notfound");
    assert!(results.is_empty(), "Should not match /notfound");
}

#[test]
fn test_match_all_with_params() {
    let mut builder = PathRadixBuilder::new();
    builder.insert("/api/:version/users", 1).unwrap();
    builder.insert("/api/v1/users", 2).unwrap();
    let tree = builder.freeze().unwrap();

    // Should match both parametric and static routes
    let results = tree.match_all("/api/v1/users");
    assert!(results.contains(&1), "Should match parametric /api/:version/users");
    assert!(results.contains(&2), "Should match static /api/v1/users");
}

#[test]
fn test_match_all_prefixes_still_works() {
    let mut builder = PathRadixBuilder::new();
    builder.insert("/api", 1).unwrap();
    builder.insert("/api/users", 2).unwrap();
    let tree = builder.freeze().unwrap();

    // match_all should find all matching prefixes
    let results = tree.match_all("/api/users/123");
    assert!(results.contains(&1), "Should match prefix /api");
    assert!(results.contains(&2), "Should match prefix /api/users");
}

#[test]
fn visitor_preserves_branch_value_and_boundary_order() {
    use PathMatchKind::{FullyConsumed as Full, PartialSegment as Partial, SegmentBoundary as Boundary};

    let mut builder = PathRadixBuilder::new();
    for (path, value) in [("/x/:id", 1), ("/x/:id/tail", 2), ("/x/fixed", 3), ("/x/", 4)] {
        builder.insert(path, value).unwrap();
    }
    let tree = builder.freeze().unwrap();
    for (path, expected) in [
        (
            "/x/fixed/tail",
            vec![(4, Boundary), (1, Boundary), (2, Full), (3, Boundary)],
        ),
        ("/x/fixedly", vec![(4, Boundary), (1, Full), (3, Partial)]),
        ("/x/", vec![(4, Full)]),
        ("/x//tail", vec![(4, Boundary)]),
        ("/missing", vec![]),
        ("", vec![]),
    ] {
        let mut visited = Vec::new();
        tree.for_each_match_ext(path, |value, kind| visited.push((value, kind)));
        assert_eq!(visited, expected, "{path}");
        assert_eq!(tree.match_all_ext(path).as_slice(), expected.as_slice(), "{path}");
    }

    let empty = PathRadixBuilder::new().freeze().unwrap();
    empty.for_each_match_ext("/x", |_, _| panic!("empty tree yielded a match"));
}

#[test]
fn visitor_preserves_more_than_inline_results() {
    use PathMatchKind::{FullyConsumed, SegmentBoundary};

    let mut builder = PathRadixBuilder::new();
    let mut path = String::new();
    let mut expected = Vec::new();
    for value in 1..=12 {
        path.push_str("/a");
        builder.insert(&path, value).unwrap();
        expected.push((value as u32, if value == 12 { FullyConsumed } else { SegmentBoundary }));
    }
    let tree = builder.freeze().unwrap();
    let mut visited = Vec::new();
    tree.for_each_match_ext(&path, |value, kind| visited.push((value, kind)));
    assert_eq!(visited, expected);
    assert_eq!(tree.match_all_ext(&path).as_slice(), expected.as_slice());
}

#[test]
fn static_child_lookup_preserves_dfs_results_across_fanouts() {
    use PathMatchKind::{FullyConsumed, PartialSegment, SegmentBoundary};

    let alphabet = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    for fanout in [0, 1, 4, 5, 26, 62] {
        let mut builder = PathRadixBuilder::new();
        builder.insert("/fan/", 100).unwrap();
        builder.insert("/fan/:value", 101).unwrap();
        for (index, byte) in alphabet[..fanout].iter().enumerate() {
            builder
                .insert(&format!("/fan/{}", char::from(*byte)), index + 1)
                .unwrap();
        }
        let tree = builder.freeze().unwrap();
        for (index, byte) in alphabet.iter().chain(std::iter::once(&b'!')).enumerate() {
            for suffix in ["", "tail", "/tail"] {
                let path = format!("/fan/{}{suffix}", char::from(*byte));
                let mut expected = vec![
                    (100, SegmentBoundary),
                    (
                        101,
                        if suffix.starts_with('/') {
                            SegmentBoundary
                        } else {
                            FullyConsumed
                        },
                    ),
                ];
                if index < fanout {
                    let kind = match suffix {
                        "" => FullyConsumed,
                        "/tail" => SegmentBoundary,
                        _ => PartialSegment,
                    };
                    expected.push((index as u32 + 1, kind));
                }
                assert_eq!(
                    tree.match_all_ext(&path).as_slice(),
                    expected.as_slice(),
                    "{fanout}: {path}"
                );
                let ids: Vec<_> = expected.iter().map(|&(value, _)| value).collect();
                assert_eq!(tree.match_all(&path).as_slice(), ids.as_slice(), "{fanout}: {path}");
            }
        }
        assert_eq!(tree.match_all_ext("/fan/").as_slice(), &[(100, FullyConsumed)]);
        assert!(tree.match_all_ext("/other/a").is_empty());
        assert!(tree.match_all("/other/a").is_empty());
    }
}

#[test]
fn static_walk_preserves_dfs_values_kinds_and_order() {
    // The fixed ':' and 'o' children plus two or three letters exercise
    // the switch from linear search (4 children) to binary search (5).
    for extra in [0, 1, 2, 3, 4, 5, 26] {
        let mut builder = PathRadixBuilder::new();
        for (idx, key) in ["/", "/api", "/api/", "/api/orders", "/api/::id", "/api", "/api"]
            .iter()
            .enumerate()
        {
            builder.insert(key, idx + 1).unwrap();
        }
        for i in 0..extra {
            builder
                .insert(&format!("/api/{}-item", char::from(b'a' + i)), 10 + i as usize)
                .unwrap();
        }
        let tree = builder.freeze().unwrap();
        assert!(!tree.has_params);
        if matches!(extra, 2 | 3) {
            assert!(tree
                .nodes
                .iter()
                .any(|node| node.children_count == u16::from(extra) + 2));
        }
        for key in [
            "",
            "/",
            "/x",
            "/api",
            "/apix",
            "/api/",
            "/api//",
            "/api/:id",
            "/api/orders",
            "/api/orders/a",
            "/api/ordersX",
            "/api/a-item",
            "/api/b-item/tail",
            "/api/c-item",
            "/api/d-item",
            "/api/z-item/tail",
        ] {
            let mut expected = Vec::new();
            tree.visit_with_params(key, |v, k| expected.push((v, k)));
            assert_eq!(tree.match_all_ext(key).as_slice(), expected, "{extra} {key}");
            assert!(tree.match_all(key).iter().copied().eq(expected.iter().map(|p| p.0)));
        }
    }
    let mut builder = PathRadixBuilder::new();
    builder.insert("/a/b/c/:id", 1).unwrap();
    assert!(builder.freeze().unwrap().has_params);
}
