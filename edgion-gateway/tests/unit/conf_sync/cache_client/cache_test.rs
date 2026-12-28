use super::*;
use k8s_openapi::api::core::v1::ConfigMap;
use kube::core::ObjectMeta;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Weak;

#[derive(kube::Resource, serde::Deserialize)]
#[resource(inherit = "ConfigMap")]
struct SnapshotProbe {
    metadata: ObjectMeta,
    #[serde(skip)]
    clones: Arc<AtomicUsize>,
    #[serde(skip)]
    cache: Weak<RwLock<CacheData<Self>>>,
}

edgion_resources::impl_resource_meta!(SnapshotProbe, ConfigMap, "ConfigMap");

impl Clone for SnapshotProbe {
    fn clone(&self) -> Self {
        self.clones.fetch_add(1, Ordering::Relaxed);
        Self {
            metadata: self.metadata.clone(),
            clones: self.clones.clone(),
            cache: self.cache.clone(),
        }
    }
}

impl serde::Serialize for SnapshotProbe {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // Replace the entire generation on the first item, without blocking on a leaked read lock.
        let cache = self.cache.upgrade().unwrap();
        let mut writer = cache
            .try_write()
            .expect("serialization must run outside the cache lock");
        if writer.sync_version() == 1 {
            writer.reset(Vec::new(), 2);
        }
        let name = self.metadata.name.as_deref().unwrap();
        if name == "invalid" {
            return Err(serde::ser::Error::custom("intentional serialization failure"));
        }
        serializer.serialize_str(name)
    }
}

#[test]
fn json_listing_keeps_the_snapshot_without_cloning_resources() {
    let cache = ClientCache::<SnapshotProbe>::new("id".into(), "test".into());
    let clones = Arc::new(AtomicUsize::new(0));
    let resources = ["first", "invalid", "last"].map(|name| SnapshotProbe {
        metadata: ObjectMeta {
            name: Some(name.into()),
            ..Default::default()
        },
        clones: clones.clone(),
        cache: Arc::downgrade(&cache.cache_data),
    });
    cache.reset(resources.into(), 1);
    let expected: Vec<_> = cache.keys().into_iter().filter(|key| key != "invalid").collect();

    let listed = cache.list_json_dyn();
    assert_eq!(clones.load(Ordering::Relaxed), 0);
    assert_eq!(listed, expected);
    assert!(cache.is_empty());
}
