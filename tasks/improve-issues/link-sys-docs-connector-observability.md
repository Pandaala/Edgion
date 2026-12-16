# link-sys-docs-connector-observability: Connector guide advertises unsupported settings

The Observability section in both `docs/en/ops-guide/infrastructure/connectors.md`
and `docs/zh-CN/ops-guide/infrastructure/connectors.md` presents an
`observability` block for Etcd and Elasticsearch. The Etcd section contradicts
that advice and `edgion-resources/src/resources/link_sys/etcd.rs` defines no
such field on `EtcdClientConfig`. Operators following the example cannot
configure Etcd logging or metrics through that block.

Check the Elasticsearch schema and runtime as well, then align the shared
example, provider tables and both translations with the supported fields.
Verify the examples against typed validation and run agent-doc validation.
