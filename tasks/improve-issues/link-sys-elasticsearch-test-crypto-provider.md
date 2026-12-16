# LinkSys Elasticsearch tests depend on process-wide rustls initialization

`cargo test -p edgion-gateway --lib link_sys::` failed in nine Elasticsearch
apply, bulk and ops tests with no rustls crypto provider configured. The
failure also reproduced with a single test thread and for
`probe_cluster_health_false_on_unreachable` alone. That test builds a
reqwest client directly before calling the probe, without going through
Gateway startup or the LinkSys runtime registry.

The workspace uses reqwest with `rustls-no-provider`. Other test modules
install a process-wide provider, which can mask the missing setup.
Ensure the affected tests initialize their own prerequisites without changing
production TLS policy. Verify the isolated ops case and the full LinkSys
unit filter in fresh processes.
