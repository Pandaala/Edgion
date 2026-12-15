# test-dns-01: DNS restoration unit test waits for a live Gateway annotation

- Category: test gap
- Scope: edgion-tests, local mode

Run `cargo test -p edgion-tests --lib dynamic::ctx::restoration_tests` with
`EDGION_TEST_K8S_MODE` unset. The DNS family restoration case fails on its
baseline run after 15 seconds waiting for `dns-lookup-family=ipv6Only`.

`tests/unit/client/dynamic/restoration_test.rs` supplies a recorder and an
empty Gateway URL. The recorder intercepts apply and phase operations, but
`src/client/dynamic/scenarios/dns_resolution_flap.rs::wait_gateway_family_annotation`
performs an HTTP request directly. Its relative URL cannot yield an annotation,
so failure injection never runs. The DNS case calls its own scenario directly,
independently of the list of shared restoration scenarios.

Cover the annotation barrier in the test recorder, including an injected error
and subsequent fixture restoration. Preserve the live Gateway observation in
integration runs. Verify the local unit test without network services and keep
the existing Kubernetes branch separate.
