# Route status patch regression uses a valid rule for its rejected-rule case

The second generation in `resolved_refs_message_fits_both_route_status_patches`
adds a well-formed `example.com/Unsupported` ExtensionRef to every rule. It
expects `Accepted=False/UnsupportedValue` alongside bounded missing-Service
diagnostics. The current HTTPRoute and GRPCRoute handlers preserve a rule with
an unsupported extension target. The test stops at the acceptance assertion
before reaching its remaining patch and schema checks.

Reproduced at unmodified baseline `9752f4b0f` and in the working tree with the single-test filter
`cargo test -p edgion-controller --lib resolved_refs_message_fits_both_route_status_patches`.
The status fixture and the two route validation branches are outside the
resource-supervision call chain.

Validate a schema-admissible fixture that actually rejects every rule for both
route types. Preserve the first generation, bounded-message and missing-Service
assertions, observed generation and persisted patch checks. Verify both routes
reach the second-generation assertions. Check the verification history in
`skills/04-review/status/regression-guards/deterministic-condition-messages.md`.
