use super::*;
use crate::RefDenied;
use serde_json::json;

fn http(reference: serde_json::Value) -> EdgionPlugins {
    serde_json::from_value(json!({"metadata":{"name":"owner"},"spec":{"requestPlugins":[{
        "type":"IpRestriction","enable":false,"config":{"allowRefs":[reference],"denyRefs":[{"name":"deny"}]}
    }]}}))
    .unwrap()
}
#[test]
fn actual_disabled_http_slots_keep_default_identity_and_cannot_freeze() {
    let owner = http(json!({"name":"allow"}));
    let prepared = PreparedIpListReferences::from_plugins(&owner);
    let binding = prepared.bind_plugins(&owner).unwrap();
    let entry = binding.http_entry(0).unwrap();
    let refs = entry.references();
    refs.validate_owner().unwrap();
    for token in refs.allow().chain(refs.deny()) {
        let bound = token.validated().unwrap();
        assert_eq!(bound.source().group_kind().kind(), "EdgionPlugins");
        assert_eq!(bound.source().scope().namespace(), Some("default"));
        assert_eq!(bound.target().scope().namespace(), Some("default"));
        assert_eq!(bound.target().group_kind().kind(), "EdgionConfigData");
        assert!(token.freeze().is_err());
    }
}
#[test]
fn owner_failure_is_separate_from_invalid_target_and_inline_owner_needs_no_name() {
    let owner = http(json!({"name":"nets","namespace":""}));
    let prepared = PreparedIpListReferences::from_plugins(&owner);
    let binding = prepared.bind_plugins(&owner).unwrap();
    let refs = binding.http_entry(0).unwrap().references();
    assert!(refs.validate_owner().is_ok());
    assert!(refs.allow().next().unwrap().validated().is_err());
    let mut owner = owner;
    owner.metadata.namespace = Some(String::new());
    let prepared = PreparedIpListReferences::from_plugins(&owner);
    let binding = prepared.bind_plugins(&owner).unwrap();
    assert!(binding.http_entry(0).unwrap().references().validate_owner().is_err());
    let owner: EdgionPlugins =
        serde_json::from_value(json!({"metadata":{},"spec":{"requestPlugins":[{"type":"IpRestriction","config":{}}]}}))
            .unwrap();
    let prepared = PreparedIpListReferences::from_plugins(&owner);
    assert!(prepared
        .bind_plugins(&owner)
        .unwrap()
        .http_entry(0)
        .unwrap()
        .references()
        .validate_owner()
        .is_ok());
}
#[test]
fn authored_topology_drift_rejects_but_denial_marker_updates_remain_bound() {
    let mut owner = http(json!({"name":"allow"}));
    let prepared = PreparedIpListReferences::from_plugins(&owner);
    let EdgionPlugin::IpRestriction(config) = &mut owner.spec.request_plugins.as_mut().unwrap()[0].plugin else {
        panic!()
    };
    config.refs.allow_refs.as_mut().unwrap()[0].ref_denied = Some(RefDenied {
        target_namespace: "default".into(),
        target_name: "allow".into(),
        reason: None,
    });
    assert!(prepared.bind_plugins(&owner).is_ok());
    for mutation in ["uid", "enable", "target", "entry"] {
        let mut changed = owner.clone();
        match mutation {
            "uid" => changed.metadata.uid = Some("different".into()),
            "enable" => changed.spec.request_plugins.as_mut().unwrap()[0].enable = true,
            "entry" => changed.spec.request_plugins.as_mut().unwrap().clear(),
            _ => {
                let EdgionPlugin::IpRestriction(config) = &mut changed.spec.request_plugins.as_mut().unwrap()[0].plugin
                else {
                    panic!()
                };
                config.refs.allow_refs.as_mut().unwrap()[0].name = "other".into();
            }
        }
        assert!(matches!(
            prepared.bind_plugins(&changed),
            Err(ReferenceError::StaleBinding)
        ));
    }
}
#[test]
fn stream_profiles_and_tls_bind_actual_owner_and_detect_profile_drift() {
    let owner: EdgionStreamPlugins = serde_json::from_value(json!({"metadata":{"name":"stream"},"spec":{
        "plugins":[{"type":"IpRestriction","enable":false,"config":{"allowRefs":[{"name":"l4"}]}},
        {"type":"GlobalConnectionIpRestriction","config":{"enable":true,"activeProfile":"a","profiles":{
            "z":{"denyRefs":[{"name":"z"}]},"a":{"allowRefs":[{"name":"a"}]}}}}],
        "tlsRoutePlugins":[{"type":"IpRestriction","config":{"denyRefs":[{"name":"tls"}]}}]
    }}))
    .unwrap();
    let prepared = PreparedIpListReferences::from_stream_plugins(&owner);
    let binding = prepared.bind_stream_plugins(&owner).unwrap();
    let actual_name = |refs: BoundIpListRefs<'_>| {
        refs.allow()
            .chain(refs.deny())
            .next()
            .unwrap()
            .validated()
            .unwrap()
            .target()
            .name()
            .to_owned()
    };
    assert_eq!(actual_name(binding.connection_entry(0).unwrap().references()), "l4");
    assert_eq!(actual_name(binding.tls_entry(0).unwrap().references()), "tls");
    let profiles: Vec<_> = binding
        .global_entry(1)
        .unwrap()
        .profiles()
        .map(|(profile, refs)| (profile.to_owned(), actual_name(refs)))
        .collect();
    assert_eq!(profiles, [("a".into(), "a".into()), ("z".into(), "z".into())]);
    let mut changed = owner.clone();
    let EdgionStreamPlugin::GlobalConnectionIpRestriction(config) =
        &mut changed.spec.plugins.as_mut().unwrap()[1].plugin
    else {
        panic!()
    };
    config.profiles.remove("a");
    assert!(matches!(
        prepared.bind_stream_plugins(&changed),
        Err(ReferenceError::StaleBinding)
    ));
}

#[test]
fn all_profile_roots_share_the_verdict_for_an_inactive_profile() {
    for (inactive, supported) in [(json!({"denyRefs":[{"name":"blocked"}]}), true), (json!({}), false)] {
        let owner: EdgionStreamPlugins = serde_json::from_value(json!({
            "metadata":{"name":"stream"},
            "spec":{"plugins":[{"type":"GlobalConnectionIpRestriction","config":{
                "enable":true,"activeProfile":"a","profiles":{
                    "z":inactive,"a":{"allowRefs":[{"name":"trusted"}]}
                }
            }}]}
        }))
        .unwrap();
        let prepared = PreparedIpListReferences::from_stream_plugins(&owner);
        let binding = prepared.bind_stream_plugins(&owner).unwrap();
        let entry = binding.global_entry(0).unwrap();
        let roots: Vec<_> = entry
            .profiles()
            .map(|(name, refs)| (name, refs.is_supported()))
            .collect();
        assert_eq!(roots, [("a", supported), ("z", supported)]);
    }
}

#[test]
fn side_exchange_and_ordered_target_reordering_invalidate_prepared_slots() {
    let mut owner = http(json!({"name":"first"}));
    let EdgionPlugin::IpRestriction(config) = &mut owner.spec.request_plugins.as_mut().unwrap()[0].plugin else {
        panic!()
    };
    config.refs.allow_refs.as_mut().unwrap().push(EdgionConfigDataRef {
        name: "second".into(),
        ..Default::default()
    });
    let prepared = PreparedIpListReferences::from_plugins(&owner);
    for swap_sides in [false, true] {
        let mut changed = owner.clone();
        let EdgionPlugin::IpRestriction(config) = &mut changed.spec.request_plugins.as_mut().unwrap()[0].plugin else {
            panic!()
        };
        if swap_sides {
            std::mem::swap(&mut config.refs.allow_refs, &mut config.refs.deny_refs);
        } else {
            config.refs.allow_refs.as_mut().unwrap().swap(0, 1);
        }
        assert!(matches!(
            prepared.bind_plugins(&changed),
            Err(ReferenceError::StaleBinding)
        ));
    }
}

fn geo_owner() -> crate::EdgionPlugins {
    serde_json::from_value(serde_json::json!({"metadata":{"name":"geo","namespace":"source"},"spec":{"requestPlugins":[{"type":"GeoIpLocation","config":{"failOpen":false,"allowRuleGroups":[{"rules":[{"source":"DirectPeerIp","key":"cidr","ipRefs":[{"name":"networks","namespace":"target"}]}]}]}}]}})).unwrap()
}

#[test]
fn geo_actual_loan_rejects_wrong_scope_source_domain_and_authored_retarget() {
    use crate::resources::edgion_plugins::ip_reference_set::{IpReadDomain, IpReadScope};
    let mut owner = geo_owner();
    let prepared = PreparedIpListReferences::from_plugins(&owner);
    prepared
        .visit_plugins_mut(&mut owner, |field| {
            let BoundIpListFieldMut::Geo(mut leaf) = field else {
                panic!("expected Geo field")
            };
            assert!(leaf.is_supported());
            assert!(leaf.set_read_scopes(&[IpReadScope::SameNamespace]).is_err());
            leaf.set_read_scopes(&[IpReadScope::ClusterOnly]).unwrap();
        })
        .unwrap();
    prepared
        .visit_geo_plugins(&owner, |leaf| {
            assert_eq!(leaf.read_scopes().unwrap(), Some(vec![IpReadScope::ClusterOnly]));
            assert_eq!(
                leaf.config().resolved_refs.as_deref().unwrap().domain,
                IpReadDomain::IpList
            );
        })
        .unwrap();
    let EdgionPlugin::GeoIpLocation(config) = &mut owner.spec.request_plugins.as_mut().unwrap()[0].plugin else {
        panic!("expected GeoIpLocation");
    };
    config.allow_rule_groups[0].rules[0]
        .cidr
        .resolved_refs
        .as_mut()
        .unwrap()
        .domain = IpReadDomain::Condition;
    prepared
        .visit_geo_plugins(&owner, |leaf| assert!(leaf.read_scopes().is_err()))
        .unwrap();
    prepared
        .visit_plugins_mut(&mut owner, |field| {
            let BoundIpListFieldMut::Geo(mut leaf) = field else {
                panic!("expected Geo field")
            };
            leaf.set_read_scopes(&[IpReadScope::ClusterOnly]).unwrap()
        })
        .unwrap();
    let EdgionPlugin::GeoIpLocation(config) = &mut owner.spec.request_plugins.as_mut().unwrap()[0].plugin else {
        unreachable!()
    };
    config.allow_rule_groups[0].rules[0].source =
        crate::resources::edgion_plugins::plugin_configs::GeoRuleSource::RemoteIp;
    assert!(prepared.bind_plugins(&owner).is_err());
}

#[test]
fn geo_disabled_and_wrong_stage_remain_clearable_without_consuming_authority() {
    let mut owner = geo_owner();
    owner.spec.request_plugins.as_mut().unwrap()[0].enable = false;
    let prepared = PreparedIpListReferences::from_plugins(&owner);
    let mut count = 0;
    prepared
        .visit_plugins_mut(&mut owner, |field| {
            let BoundIpListFieldMut::Geo(leaf) = field else {
                panic!("expected Geo field")
            };
            count += 1;
            assert!(!leaf.is_supported());
        })
        .unwrap();
    assert_eq!(count, 1);
    let entry = owner.spec.request_plugins.take().unwrap().remove(0);
    owner.spec.upstream_response_body_filter_plugins =
        Some(vec![
            serde_json::from_value(serde_json::to_value(entry).unwrap()).unwrap()
        ]);
    let prepared = PreparedIpListReferences::from_plugins(&owner);
    prepared
        .visit_geo_plugins(&owner, |leaf| assert!(!leaf.is_supported()))
        .unwrap();
}

#[test]
fn actual_condition_trust_proof_cannot_be_transplanted_into_geo_root_zero() {
    use crate::resources::edgion_plugins::ip_reference_set::IpReadScope;
    use crate::resources::refs::condition_fields::PreparedConditionReferences;
    let mut owner: crate::EdgionPlugins=serde_json::from_value(serde_json::json!({"metadata":{"name":"geo","namespace":"source"},"spec":{"requestPlugins":[{"type":"RealIp","config":{"trustedIpRefs":[{"name":"networks","namespace":"target"}]}},{"type":"GeoIpLocation","config":{"failOpen":false,"allowRuleGroups":[{"rules":[{"source":"DirectPeerIp","key":"cidr","ipRefs":[{"name":"networks","namespace":"target"}]}]}]}}]}})).unwrap();
    let condition = PreparedConditionReferences::from_plugins(&owner);
    condition
        .visit_ip_mut(&mut owner, |mut leaf| {
            leaf.set_read_scopes(&[IpReadScope::ClusterOnly]).unwrap()
        })
        .unwrap();
    let mut proof = None;
    condition
        .visit_ip(&owner, |leaf| proof = leaf.config().resolved_refs.clone())
        .unwrap();
    let geo = PreparedIpListReferences::from_plugins(&owner);
    geo.visit_plugins_mut(&mut owner, |field| {
        let BoundIpListFieldMut::Geo(leaf) = field else {
            panic!()
        };
        leaf.config.resolved_refs = proof.clone();
    })
    .unwrap();
    geo.visit_geo_plugins(&owner, |leaf| {
        assert!(
            leaf.read_scopes().is_err(),
            "same owner/root/leaf/targets cannot cross catalogue domain"
        )
    })
    .unwrap();
}

#[test]
fn acl_actual_side_profile_source_domain_proofs_reject_transplants() {
    use crate::resources::edgion_plugins::ip_reference_set::IpReadScope;
    let mut owner:EdgionPlugins=serde_json::from_value(json!({"metadata":{"name":"owner","namespace":"default"},
        "spec":{"requestPlugins":[{"type":"IpRestriction","config":{"allowRefs":[{"name":"a"},{"name":"b"}],"denyRefs":[{"name":"a"}]}}]}})).unwrap();
    let prepared = PreparedIpListReferences::from_plugins(&owner);
    prepared
        .visit_plugins_mut(&mut owner, |field| {
            let BoundIpListFieldMut::Acl(mut leaf) = field else {
                panic!("expected Acl field")
            };
            leaf.set_read_scopes(
                IpListSide::Allow,
                &[IpReadScope::SameNamespace, IpReadScope::SameNamespace],
            )
            .unwrap();
            leaf.set_read_scopes(IpListSide::Deny, &[IpReadScope::SameNamespace])
                .unwrap();
        })
        .unwrap();
    let wire = serde_json::to_value(&owner).unwrap();
    let valid = |value: serde_json::Value, side| {
        let owner: EdgionPlugins = serde_json::from_value(value).unwrap();
        let prepared = PreparedIpListReferences::from_plugins(&owner);
        let binding = prepared.bind_plugins(&owner).unwrap();
        binding.http_entry(0).unwrap().references().read_scopes(side).is_ok()
    };
    assert!(valid(wire.clone(), IpListSide::Allow));
    for mutation in ["side", "order", "source", "domain", "scope"] {
        let mut changed = wire.clone();
        match mutation {
            "side" => {
                changed["spec"]["requestPlugins"][0]["config"]["resolvedDenyRefs"] =
                    changed["spec"]["requestPlugins"][0]["config"]["resolvedAllowRefs"].clone()
            }
            "order" => changed["spec"]["requestPlugins"][0]["config"]["allowRefs"]
                .as_array_mut()
                .unwrap()
                .reverse(),
            "source" => changed["metadata"]["name"] = json!("retargeted"),
            "domain" => {
                changed["spec"]["requestPlugins"][0]["config"]["resolvedAllowRefs"]["domain"] = json!("condition")
            }
            "scope" => {
                changed["spec"]["requestPlugins"][0]["config"]["allowRefs"][0]["namespace"] = json!("other");
                changed["spec"]["requestPlugins"][0]["config"]["resolvedAllowRefs"]["slots"][0]["namespace"] =
                    json!("other");
            }
            _ => unreachable!(),
        }
        assert!(
            !valid(
                changed,
                if mutation == "side" {
                    IpListSide::Deny
                } else {
                    IpListSide::Allow
                }
            ),
            "{mutation}"
        );
    }
    let mut stream:EdgionStreamPlugins=serde_json::from_value(json!({"metadata":{"name":"profiles","namespace":"default"},
        "spec":{"plugins":[{"type":"GlobalConnectionIpRestriction","config":{"enable":true,"activeProfile":"a","profiles":{
            "a":{"allowRefs":[{"name":"shared"}]},"b":{"allowRefs":[{"name":"shared"}]}
        }}}]}})).unwrap();
    let prepared = PreparedIpListReferences::from_stream_plugins(&stream);
    prepared
        .visit_stream_plugins_mut(&mut stream, |field| {
            let BoundIpListFieldMut::Acl(mut leaf) = field else {
                panic!("expected Acl field")
            };
            leaf.set_read_scopes(IpListSide::Allow, &[IpReadScope::SameNamespace])
                .unwrap()
        })
        .unwrap();
    let mut encoded = serde_json::to_value(&stream).unwrap();
    encoded["spec"]["plugins"][0]["config"]["profiles"]["b"]["resolvedAllowRefs"] =
        encoded["spec"]["plugins"][0]["config"]["profiles"]["a"]["resolvedAllowRefs"].clone();
    let changed: EdgionStreamPlugins = serde_json::from_value(encoded).unwrap();
    let new_prepared = PreparedIpListReferences::from_stream_plugins(&changed);
    let binding = new_prepared.bind_stream_plugins(&changed).unwrap();
    let entry = binding.global_entry(0).unwrap();
    assert!(entry
        .profiles()
        .find(|(name, _)| *name == "b")
        .unwrap()
        .1
        .read_scopes(IpListSide::Allow)
        .is_err());
    let EdgionStreamPlugin::GlobalConnectionIpRestriction(config) =
        &mut stream.spec.plugins.as_mut().unwrap()[0].plugin
    else {
        panic!()
    };
    let renamed = config.profiles.remove("a").unwrap();
    config.profiles.insert("z".into(), renamed);
    config.active_profile = "z".into();
    assert!(prepared.bind_stream_plugins(&stream).is_err());
}

#[test]
fn inactive_acl_sites_clear_imported_authority_across_stages() {
    let owner: EdgionPlugins = serde_json::from_value(json!({"metadata":{"name":"inactive"},"spec":{
        "requestPlugins":[{"type":"IpRestriction","enable":false,"config":{"allowRefs":[{"name":"request"}]}}],
        "responseHeaderPlugins":[{"type":"IpRestriction","config":{"allowRefs":[{"name":"response-filter"}]}}],
        "responseBodyPlugins":[{"type":"IpRestriction","config":{"allowRefs":[{"name":"response-body"}]}}],
        "asyncResponsePlugins":[{"type":"IpRestriction","config":{"allowRefs":[{"name":"response"}]}}]
    }}))
    .unwrap();
    let prepared = PreparedIpListReferences::from_plugins(&owner);
    let binding = prepared.bind_plugins(&owner).unwrap();
    let refs = binding.http_entry(0).unwrap().references();
    assert_eq!(
        refs.allow().next().unwrap().validated().unwrap().target().name(),
        "request"
    );
    assert!(!refs.is_supported());
    let mut cleared_owner = owner.clone();
    let prepared = PreparedIpListReferences::from_plugins(&cleared_owner);
    prepared
        .visit_plugins_mut(&mut cleared_owner, |field| {
            let BoundIpListFieldMut::Acl(mut refs) = field else {
                panic!("expected Acl field")
            };
            refs.set_read_scopes(IpListSide::Allow, &[IpReadScope::Denied]).unwrap();
        })
        .unwrap();
    let mut wire = serde_json::to_value(&cleared_owner).unwrap();
    let proof = wire["spec"]["requestPlugins"][0]["config"]["resolvedAllowRefs"].clone();
    assert!(proof.is_object());
    let stages = [
        "requestPlugins",
        "responseHeaderPlugins",
        "responseBodyPlugins",
        "asyncResponsePlugins",
    ];
    for stage in stages {
        let config = &mut wire["spec"][stage][0]["config"];
        config["resolvedAllowRefs"] = proof.clone();
        config["allowRefs"][0]["refDenied"] = json!({"targetNamespace":"default","targetName":"stale"});
    }
    let mut cleared_owner = serde_json::from_value(wire).unwrap();
    let mut visited = 0;
    prepared
        .visit_plugins_mut(&mut cleared_owner, |field| {
            let BoundIpListFieldMut::Acl(refs) = field else {
                panic!("expected Acl field")
            };
            assert!(!refs.is_supported());
            assert!(refs.borrowed().read_scopes(IpListSide::Allow).unwrap().is_none());
            assert!(refs.config.allow_refs.as_ref().unwrap()[0].ref_denied.is_none());
            visited += 1;
        })
        .unwrap();
    assert_eq!(visited, 1);
    let wire = serde_json::to_value(&cleared_owner).unwrap();
    for stage in stages {
        let config = &wire["spec"][stage][0]["config"];
        assert!(config["allowRefs"][0]["refDenied"].is_null());
        assert!(config["resolvedAllowRefs"].is_null());
    }
    let owner:EdgionStreamPlugins=serde_json::from_value(json!({"metadata":{"name":"inactive"},"spec":{
        "plugins":[{"type":"IpRestriction","enable":false,"config":{"allowRefs":[{"name":"connection"}]}},
            {"type":"GlobalConnectionIpRestriction","enable":false,"config":{"enable":true,"activeProfile":"base","profiles":{"base":{"allowRefs":[{"name":"outer-gcir"}]}}}},
            {"type":"GlobalConnectionIpRestriction","config":{"enable":false,"activeProfile":"base","profiles":{"base":{"allowRefs":[{"name":"inner-gcir"}]}}}}],
        "tlsRoutePlugins":[{"type":"IpRestriction","enable":false,"config":{"allowRefs":[{"name":"tls"}]}}]
    }})).unwrap();
    let prepared = PreparedIpListReferences::from_stream_plugins(&owner);
    let binding = prepared.bind_stream_plugins(&owner).unwrap();
    assert!(!binding.connection_entry(0).unwrap().references().is_supported());
    for index in [1, 2] {
        assert!(binding
            .global_entry(index)
            .unwrap()
            .profiles()
            .all(|(_, refs)| !refs.is_supported()));
    }
    assert!(!binding.tls_entry(0).unwrap().references().is_supported());
}

#[test]
fn standalone_ip_comparison_preserves_namespace_presence_order_and_wire_variant() {
    let mut owner = http(json!({"name": "first"}));
    let EdgionPlugin::IpRestriction(config) = &mut owner.spec.request_plugins.as_mut().unwrap()[0].plugin else {
        panic!()
    };
    config
        .refs
        .allow_refs
        .as_mut()
        .unwrap()
        .push(serde_json::from_value(json!({"name": "second", "namespace": "ops"})).unwrap());
    let mut prepared = PreparedIpListReferences::from_plugins(&owner);
    assert!(prepared.bind_plugins(&owner).is_ok());
    for mutation in [
        "namespace-empty",
        "namespace-explicit",
        "namespace-omitted",
        "order",
        "length",
        "presence",
    ] {
        let mut changed = owner.clone();
        let EdgionPlugin::IpRestriction(config) = &mut changed.spec.request_plugins.as_mut().unwrap()[0].plugin else {
            panic!()
        };
        let refs = config.refs.allow_refs.as_mut().unwrap();
        match mutation {
            "namespace-empty" => refs[0].namespace = Some(String::new()),
            "namespace-explicit" => refs[0].namespace = Some("default".into()),
            "namespace-omitted" => refs[1].namespace = None,
            "order" => refs.swap(0, 1),
            "length" => {
                refs.pop();
            }
            _ => config.refs.allow_refs = None,
        }
        assert!(
            matches!(prepared.bind_plugins(&changed), Err(ReferenceError::StaleBinding)),
            "{mutation}"
        );
        assert!(PreparedIpListReferences::from_plugins(&changed)
            .bind_plugins(&changed)
            .is_ok());
    }
    prepared.snapshot.roots[0].refs[0].as_mut().unwrap()[0].wire = FieldWire::Descriptor {
        name: "first".into(),
        key: String::new(),
    };
    assert!(matches!(
        prepared.bind_plugins(&owner),
        Err(ReferenceError::StaleBinding)
    ));
}

fn mixed_geo_entries() -> serde_json::Value {
    let cidr = json!({
        "source": "DirectPeerIp", "key": "cidr",
        "ipRefs": [{"name":"nets","refDenied":{"targetNamespace":"default","targetName":"nets"}}]
    });
    let country = json!({"source":"DirectPeerIp","key":"country","values":["GB"]});
    let valid = json!({
        "type":"GeoIpLocation",
        "config":{"failOpen":false,"allowRuleGroups":[{"rules":[cidr, country, cidr]}]}
    });
    json!([valid, valid])
}

fn bind_supported_geo_rule(field: BoundIpListFieldMut<'_>) {
    let BoundIpListFieldMut::Geo(mut leaf) = field else {
        panic!("expected Geo field")
    };
    if leaf.is_supported() {
        leaf.set_read_scopes(&[IpReadScope::SameNamespace]).unwrap();
    } else {
        assert!(leaf.set_read_scopes(&[IpReadScope::SameNamespace]).is_err());
    }
}

fn check_geo_entry(entry: BoundGeoIpEntry<'_>, valid: bool) {
    let leaves: Vec<_> = entry.leaves().collect();
    assert_eq!(leaves.len(), 3);
    for (index, leaf) in leaves.into_iter().enumerate() {
        let expected = valid && index != 1;
        assert_eq!(leaf.is_supported(), expected);
        assert_eq!(
            leaf.read_scopes().unwrap(),
            expected.then(|| vec![IpReadScope::SameNamespace])
        );
        assert!(leaf
            .config()
            .ip_refs
            .iter()
            .all(|reference| reference.ref_denied.is_none()));
    }
}

#[test]
fn http_geo_bind_rechecks_plugin_verdict_and_clears_all_siblings_after_invalid_edit() {
    let mut owner: EdgionPlugins = serde_json::from_value(json!({
        "metadata":{"name":"geo"}, "spec":{"requestPlugins":mixed_geo_entries()}
    }))
    .unwrap();
    let prepared = PreparedIpListReferences::from_plugins(&owner);
    prepared.visit_plugins_mut(&mut owner, bind_supported_geo_rule).unwrap();
    let EdgionPlugin::GeoIpLocation(config) = &mut owner.spec.request_plugins.as_mut().unwrap()[1].plugin else {
        panic!("expected GeoIpLocation")
    };
    // The reference topology is identical. Losing failOpen invalidates the whole plugin.
    config.fail_open = None;
    assert!(prepared
        .visit_geo_plugins(&owner, |_| panic!("stale callback"))
        .is_err());
    let current = PreparedIpListReferences::from_plugins(&owner);
    current.visit_plugins_mut(&mut owner, bind_supported_geo_rule).unwrap();
    let binding = current.bind_plugins(&owner).unwrap();
    check_geo_entry(binding.geo_entry(0).unwrap(), true);
    check_geo_entry(binding.geo_entry(1).unwrap(), false);
}

#[test]
fn stream_geo_bind_rechecks_layer_and_clears_disabled_and_invalid_siblings() {
    let mut owner: EdgionStreamPlugins = serde_json::from_value(json!({
        "metadata":{"name":"geo"}, "spec":{"plugins":mixed_geo_entries()}
    }))
    .unwrap();
    let prepared = PreparedIpListReferences::from_stream_plugins(&owner);
    prepared
        .visit_stream_plugins_mut(&mut owner, bind_supported_geo_rule)
        .unwrap();
    let binding = prepared.bind_stream_plugins(&owner).unwrap();
    check_geo_entry(binding.geo_entry(0).unwrap(), true);
    check_geo_entry(binding.geo_entry(1).unwrap(), true);

    // RemoteIp changes the snapshot but remains valid for TCPRoute admission.
    let entries = owner.spec.plugins.as_mut().unwrap();
    let EdgionStreamPlugin::GeoIpLocation(config) = &mut entries[1].plugin else {
        panic!("expected GeoIpLocation")
    };
    config.allow_rule_groups[0].rules[1].source = GeoRuleSource::RemoteIp;
    assert!(matches!(
        prepared.visit_geo_stream_plugins(&owner, |_| panic!("stale callback")),
        Err(ReferenceError::StaleBinding)
    ));
    let remote = PreparedIpListReferences::from_stream_plugins(&owner);
    remote
        .visit_stream_plugins_mut(&mut owner, bind_supported_geo_rule)
        .unwrap();
    let binding = remote.bind_stream_plugins(&owner).unwrap();
    check_geo_entry(binding.geo_entry(0).unwrap(), true);
    check_geo_entry(binding.geo_entry(1).unwrap(), true);

    // An empty country list invalidates both sibling CIDR bindings.
    let entries = owner.spec.plugins.as_mut().unwrap();
    entries[0].enable = false;
    let EdgionStreamPlugin::GeoIpLocation(config) = &mut entries[1].plugin else {
        panic!("expected GeoIpLocation")
    };
    config.allow_rule_groups[0].rules[1].values.clear();
    assert!(matches!(
        remote.visit_geo_stream_plugins(&owner, |_| panic!("stale callback")),
        Err(ReferenceError::StaleBinding)
    ));
    let current = PreparedIpListReferences::from_stream_plugins(&owner);
    current
        .visit_stream_plugins_mut(&mut owner, bind_supported_geo_rule)
        .unwrap();
    let binding = current.bind_stream_plugins(&owner).unwrap();
    check_geo_entry(binding.geo_entry(0).unwrap(), false);
    check_geo_entry(binding.geo_entry(1).unwrap(), false);
}
