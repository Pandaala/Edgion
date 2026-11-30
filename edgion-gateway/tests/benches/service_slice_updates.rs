//! Measure complete discovery transactions with two one-endpoint slices per Service.
use edgion_gateway::backends::discovery::ServiceDiscoveryCoordinator;
use k8s_openapi::api::core::v1::{Service, ServicePort, ServiceSpec};
use k8s_openapi::api::discovery::v1::{Endpoint, EndpointConditions, EndpointPort, EndpointSlice};
use kube::api::ObjectMeta;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort_unstable();
    samples[samples.len() / 2]
}

fn run(service_count: usize) {
    let coordinator = ServiceDiscoveryCoordinator::new();
    let mut services = HashMap::new();
    let mut slices = HashMap::new();
    for i in 0..service_count {
        let service = format!("svc-{i}");
        let metadata = ObjectMeta {
            namespace: Some("default".into()),
            name: Some(service.clone()),
            ..Default::default()
        };
        services.insert(
            format!("default/{service}"),
            Arc::new(Service {
                metadata: metadata.clone(),
                spec: Some(ServiceSpec {
                    ports: Some(vec![ServicePort {
                        name: Some("http".into()),
                        port: 80,
                        ..Default::default()
                    }]),
                    ..Default::default()
                }),
                ..Default::default()
            }),
        );
        for part in 0..2 {
            let name = format!("{service}-{part}");
            slices.insert(
                format!("default/{name}"),
                Arc::new(EndpointSlice {
                    metadata: ObjectMeta {
                        name: Some(name),
                        labels: Some(BTreeMap::from([("kubernetes.io/service-name".into(), service.clone())])),
                        ..metadata.clone()
                    },
                    address_type: "IPv4".into(),
                    endpoints: vec![Endpoint {
                        addresses: vec![format!("10.0.{}.{}", i / 128, (i % 128) * 2 + part)],
                        ..Default::default()
                    }],
                    ports: Some(vec![EndpointPort {
                        name: Some("http".into()),
                        port: Some(8080),
                        ..Default::default()
                    }]),
                }),
            );
        }
    }
    coordinator.replace_services(&services);
    coordinator.replace_endpoint_slices(&slices);
    let key = "default/svc-0-0";
    let mut updates = Vec::new();
    let mut relists = Vec::new();
    for i in 0..8 {
        let slice = slices.get_mut(key).unwrap();
        Arc::make_mut(slice).endpoints[0].conditions = Some(EndpointConditions {
            ready: Some(i % 2 != 0),
            ..Default::default()
        });
        let change = HashMap::from([(key.to_owned(), Arc::clone(slice))]);
        let start = Instant::now();
        coordinator.update_endpoint_slices(HashMap::new(), change, Default::default());
        let update = start.elapsed();
        let current = coordinator.load_generation();
        assert_eq!(
            current.available("default/svc-0").unwrap().raw.endpoint_slices[0].endpoints[0]
                .conditions
                .as_ref()
                .unwrap()
                .ready,
            Some(i % 2 != 0)
        );
        let start = Instant::now();
        coordinator.replace_endpoint_slices(&slices);
        let relist = start.elapsed();
        assert!(Arc::ptr_eq(&current, &coordinator.load_generation()));
        if i > 0 {
            updates.push(update);
            relists.push(relist);
        }
    }
    println!(
        "services={service_count} slices={} update_median_us={} unchanged_relist_median_us={}",
        slices.len(),
        median(updates).as_micros(),
        median(relists).as_micros()
    );
}

fn main() {
    for service_count in [32, 256, 1024] {
        run(service_count);
    }
}
