---
name: geoip-code-warnings
description: Review country and continent values in HTTP and Stream GeoIpLocation rules.
knowledge_type: intentional-design
---

# GeoIpLocation country and continent code warnings

## Conclusion and scope

Operators own the accuracy of `country` and `continent` values in both allow and
deny groups. An otherwise valid rule can receive `Accepted=True` with a code
outside the built-in tables. The Gateway warns during compilation and keeps
the value, as documented in the [GeoIP guide](../../../../docs/en/ops-guide/gateway/geoip.md#rule-shape).

## Rationale and evidence

Both registrations use [GeoIpLocationConfig::check_fields](../../../../edgion-resources/src/resources/edgion_plugins/plugin_configs/geoip_location.rs).
[GeoRule::field_error](../../../../edgion-resources/src/resources/edgion_plugins/plugin_configs/geo_rule.rs)
checks rule structure. Only `compile` consults the [code tables](../../../../edgion-resources/src/geoip_codes.rs)
after ASCII uppercasing. The table module describes a possible Controller use.
Matching compares the retained values directly with [projected facts](../../../../edgion-gateway/src/geoip/info.rs).

## Alternatives and limits

The maintainer declined strict membership validation to keep typo handling
with the operator and avoid invalidating an entire policy for one code.
The accepted cost is real. A deny rule containing `UK` misses a `GB` record
and can leave it allowed by default. An allow list with the same typo can
deny intended traffic. A successful lookup with unequal values never invokes
[`failOpen`](../../observability/regression-guards/geoip-lookup-failures-follow-fail-open.md).
Structural errors still follow the existing invalid-configuration policy.

## Verification and re-evaluation

Source review confirmed the shared validation and exact comparison.
The [HTTP integration case](../../../../edgion-tests/src/client/suites/edgion_plugins/geo_restriction/geo_restriction.rs)
`invalid_iso_value_is_accepted` expects `Accepted=True` for `ZZ`. This is an
inspection of the assertion only. Revisit if the product requires code
membership at ingest or the database projection or matching semantics change.

## Resolution references

- `res3-02` — accepted operator configuration risk, no behavior change.
