use super::*;
use crate::ExternalJumpPreset;

fn external(limit: Option<u8>) -> UpstreamJumpTarget {
    UpstreamJumpTarget::External(ExternalJumpPreset {
        domain: "peer.example".into(),
        port: 443,
        use_tls: true,
        sni: "service.example".into(),
        preserve_raw_path: true,
        region_max_hops: limit,
        upstream_read_timeout_override: None,
    })
}

#[test]
fn malformed_or_duplicate_counts_exhaust_every_enabled_limit() {
    for value in [
        "",
        "0",
        "01",
        "-1",
        "+1",
        "256",
        "99999",
        "1, 2",
        "1 2",
        "duplicate",
        "binary",
    ] {
        let mut req = RequestHeader::build("GET", b"/", None).unwrap();
        match value {
            "duplicate" => {
                req.append_header("X-Edgion-Region-Hop", "1").unwrap();
                req.append_header(HEADER, "2").unwrap();
            }
            "binary" => {
                req.append_header(HEADER, HeaderValue::from_bytes(&[0xff]).unwrap())
                    .unwrap();
            }
            _ => {
                req.append_header(HEADER, value).unwrap();
            }
        }
        let mut ctx = EdgionHttpContext::new();
        ctx.region_hops = Some(take_incoming(&mut req));
        assert!(!req.headers.contains_key(&HEADER));
        assert_eq!(next_hop(&ctx), Ok(None));
        ctx.try_set_jump(external(Some(255)), 1, None);
        assert_eq!(
            next_hop(&ctx),
            Err(EdgionErrorCode::RegionRouteHopLimitExceeded),
            "{value}"
        );
    }
}

#[test]
fn higher_limits_and_disabled_enforcement_preserve_the_chain_across_retries() {
    for (incoming, limit, expected) in [("1", 2, "2"), ("2", 0, "3"), ("254", 255, "255"), ("255", 0, "255")] {
        let mut req = RequestHeader::build_no_case("GET", b"/", None).unwrap();
        req.insert_header(HEADER, incoming).unwrap();
        let mut ctx = EdgionHttpContext::new();
        ctx.region_hops = Some(take_incoming(&mut req));
        ctx.try_set_jump(external(Some(limit)), 1, None);
        for _ in 0..2 {
            req.append_header(HEADER, "7").unwrap();
            req.append_header(HEADER, "8").unwrap();
            publish(&mut req, &ctx).unwrap();
            assert_eq!(req.headers.get_all(&HEADER).iter().count(), 1);
            assert_eq!(req.headers[&HEADER], expected);
        }
        let mut next = EdgionHttpContext::new();
        next.region_hops = Some(take_incoming(&mut req));
        next.try_set_jump(external(Some(expected.parse().unwrap())), 1, None);
        assert_eq!(next_hop(&next), Err(EdgionErrorCode::RegionRouteHopLimitExceeded));
    }
}

#[test]
fn only_the_winning_region_route_controls_the_hop() {
    let mut ctx = EdgionHttpContext::new();
    ctx.region_hops = Some(1);
    ctx.try_set_jump(external(Some(1)), 100, None);
    ctx.try_set_jump(external(None), 100, None);
    assert_eq!(next_hop(&ctx), Err(EdgionErrorCode::RegionRouteHopLimitExceeded));
    ctx.try_set_jump(external(Some(2)), 101, None);
    assert_eq!(next_hop(&ctx), Ok(Some(2)));
    ctx.is_grpc_route_matched = true;
    assert_eq!(next_hop(&ctx), Ok(None));
    ctx.is_grpc_route_matched = false;
    ctx.try_set_jump(external(None), 102, None);
    assert_eq!(next_hop(&ctx), Ok(None));
    let mut req = RequestHeader::build("GET", b"/", None).unwrap();
    req.insert_header(HEADER, "3").unwrap();
    publish(&mut req, &ctx).unwrap();
    assert!(!req.headers.contains_key(&HEADER));
}
