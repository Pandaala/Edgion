# Controller notification call sites

Static navigation inventory at f7025a31e. Count literal method calls on one line excluding line comments. Entries include wrappers and forwarding calls. A method call may schedule zero or many keys. Business edges, callbacks and exclusions are explained in [the analysis](INDEX.md). Hashing a file does not imply it was reviewed in full.

| Controller source | Method and lines |
|---|---|
| [conf_mgr/conf_center/etcd/resource_controller.rs](../../edgion-controller/src/conf_mgr/conf_center/etcd/resource_controller.rs) | on_event_key 285, 295, 301, 319 · process_work_item 412, 448 |
| [conf_mgr/conf_center/file_system/resource_controller.rs](../../edgion-controller/src/conf_mgr/conf_center/file_system/resource_controller.rs) | on_event_key 360, 462, 474, 490, 519 · process_work_item 587, 643, 723, 758 |
| [conf_mgr/conf_center/kubernetes/center.rs](../../edgion-controller/src/conf_mgr/conf_center/kubernetes/center.rs) | requeue_all 1289 |
| [conf_mgr/conf_center/kubernetes/controller.rs](../../edgion-controller/src/conf_mgr/conf_center/kubernetes/controller.rs) | requeue 612, 616 |
| [conf_mgr/conf_center/kubernetes/resource_controller.rs](../../edgion-controller/src/conf_mgr/conf_center/kubernetes/resource_controller.rs) | requeue_ownership_dependents 544 · on_event_key 550 · requeue 626 · process_work_item 695 |
| [conf_mgr/processor_registry.rs](../../edgion-controller/src/conf_mgr/processor_registry.rs) | requeue 192 · requeue_with_chain 217 · requeue_all_keys 301 |
| [conf_mgr/sync_runtime/resource_processor/context.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/context.rs) | requeue 149 · requeue_with_chain 187 |
| [conf_mgr/sync_runtime/resource_processor/handlers/backend_tls_policy.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/backend_tls_policy.rs) | requeue 350, 354, 395 |
| [conf_mgr/sync_runtime/resource_processor/handlers/configmap.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/configmap.rs) | requeue 67 |
| [conf_mgr/sync_runtime/resource_processor/handlers/edgion_acme.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/edgion_acme.rs) | requeue 152 |
| [conf_mgr/sync_runtime/resource_processor/handlers/edgion_backend.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/edgion_backend.rs) | requeue 68 |
| [conf_mgr/sync_runtime/resource_processor/handlers/edgion_backend_traffic_policy.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/edgion_backend_traffic_policy.rs) | requeue 177, 572, 577, 610 |
| [conf_mgr/sync_runtime/resource_processor/handlers/edgion_config_data.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/edgion_config_data.rs) | requeue 321 |
| [conf_mgr/sync_runtime/resource_processor/handlers/edgion_gateway_config.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/edgion_gateway_config.rs) | requeue_gateways_using_config 35 · requeue 38 |
| [conf_mgr/sync_runtime/resource_processor/handlers/edgion_plugins.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/edgion_plugins.rs) | requeue 1216 |
| [conf_mgr/sync_runtime/resource_processor/handlers/edgion_stream_plugins.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/edgion_stream_plugins.rs) | requeue 311 |
| [conf_mgr/sync_runtime/resource_processor/handlers/edgion_tls.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/edgion_tls.rs) | requeue 208, 227 |
| [conf_mgr/sync_runtime/resource_processor/handlers/gateway.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/gateway.rs) | requeue 691, 733, 745, 758, 764, 800 |
| [conf_mgr/sync_runtime/resource_processor/handlers/gateway_class.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/gateway_class.rs) | requeue 197, 289 |
| [conf_mgr/sync_runtime/resource_processor/handlers/grpc_route.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/grpc_route.rs) | requeue 57, 216, 283 · requeue_changed_gateways 257, 287 |
| [conf_mgr/sync_runtime/resource_processor/handlers/http_route.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/http_route.rs) | requeue 168, 272, 346, 719 · requeue_changed_gateways 319, 350 |
| [conf_mgr/sync_runtime/resource_processor/handlers/link_sys.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/link_sys.rs) | requeue 315, 331 |
| [conf_mgr/sync_runtime/resource_processor/handlers/mod.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/mod.rs) | requeue 232 |
| [conf_mgr/sync_runtime/resource_processor/handlers/policy_ancestor_admission.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/policy_ancestor_admission.rs) | requeue 91 |
| [conf_mgr/sync_runtime/resource_processor/handlers/secret.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/secret.rs) | requeue 85 |
| [conf_mgr/sync_runtime/resource_processor/handlers/service.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/service.rs) | requeue 29, 34, 59 · requeue_dependents 116, 121 |
| [conf_mgr/sync_runtime/resource_processor/handlers/tcp_route.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/tcp_route.rs) | requeue_changed_gateways 177, 191 |
| [conf_mgr/sync_runtime/resource_processor/handlers/tls_route.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/tls_route.rs) | requeue_changed_gateways 165, 179 |
| [conf_mgr/sync_runtime/resource_processor/handlers/udp_route.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/udp_route.rs) | requeue_changed_gateways 177, 191 |
| [conf_mgr/sync_runtime/resource_processor/processor.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/processor.rs) | enqueue 508, 1043, 1121 · requeue_changes 586, 658 · requeue_changed_gateways 852, 933 · enqueue_after 1048 |
| [conf_mgr/sync_runtime/resource_processor/ref_grant/revalidation_listener.rs](../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/ref_grant/revalidation_listener.rs) | requeue 44, 80, 106, 145, 166, 193 · requeue_with_chain 274 |
| [fed_sync/fed_client/center_watch.rs](../../edgion-controller/src/fed_sync/fed_client/center_watch.rs) | requeue 170 |
| [services/credential_manager/service.rs](../../edgion-controller/src/services/credential_manager/service.rs) | requeue 954, 1585 |
| [services/dns_resolver/service.rs](../../edgion-controller/src/services/dns_resolver/service.rs) | requeue 571 |
