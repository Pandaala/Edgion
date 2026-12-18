//! Run with cargo bench -p edgion-controller --bench config_data_refs.
//! Single-threaded index operations only, with no tracing subscriber.

use edgion_controller::conf_mgr::sync_runtime::resource_processor::{
    edgion_config_data_utils::EdgionConfigDataRefManager as Buckets, BidirectionalRefManager, ResourceRef,
};
use edgion_resources::ResourceKind;
use std::collections::HashSet;
use std::hint::black_box;
use std::time::Instant;

type Paired = BidirectionalRefManager<ResourceRef>;

trait Index: Default {
    fn clear_owner(&self, owner: &ResourceRef);
    fn add(&self, key: String, owner: ResourceRef);
    fn owners(&self, key: &str) -> Vec<ResourceRef>;
}

impl Index for Buckets {
    fn clear_owner(&self, owner: &ResourceRef) {
        self.clear_refs_from(owner);
    }
    fn add(&self, key: String, owner: ResourceRef) {
        self.add_ref(key, owner);
    }
    fn owners(&self, key: &str) -> Vec<ResourceRef> {
        self.get_refs(key)
    }
}

impl Index for Paired {
    fn clear_owner(&self, owner: &ResourceRef) {
        self.clear_value_refs(owner);
    }
    fn add(&self, key: String, owner: ResourceRef) {
        self.add_ref(key, owner);
    }
    fn owners(&self, key: &str) -> Vec<ResourceRef> {
        self.get_refs(key)
    }
}

struct Fixture {
    owners: Vec<ResourceRef>,
    targets: Vec<String>,
}

impl Fixture {
    fn new(count: usize, targets: usize) -> Self {
        Self {
            owners: (0..count)
                .map(|i| ResourceRef::new(ResourceKind::EdgionPlugins, Some("bench".into()), format!("owner-{i}")))
                .collect(),
            targets: (0..targets).map(|i| format!("bench/data-{i}")).collect(),
        }
    }

    fn reconcile(&self, index: &impl Index, offset: usize) {
        for (i, owner) in self.owners.iter().enumerate() {
            index.clear_owner(owner);
            index.add(self.targets[(i + offset) % self.targets.len()].clone(), owner.clone());
        }
    }

    fn verify(&self, index: &impl Index, offset: usize) {
        for (i, key) in self.targets.iter().enumerate() {
            let first = (i + self.targets.len() - offset) % self.targets.len();
            let expected: HashSet<_> = self.owners.iter().skip(first).step_by(self.targets.len()).collect();
            let actual = index.owners(key);
            assert_eq!(actual.len(), expected.len());
            assert!(actual.iter().collect::<HashSet<_>>() == expected);
        }
    }

    fn sample<I: Index>(&self) -> [u128; 4] {
        let index = I::default();
        let start = Instant::now();
        self.reconcile(&index, 0);
        let load = start.elapsed().as_nanos();
        self.verify(&index, 0);

        let start = Instant::now();
        self.reconcile(&index, 1);
        let update = start.elapsed().as_nanos();
        self.verify(&index, 1);

        let start = Instant::now();
        for _ in 0..32 {
            for key in &self.targets {
                black_box(index.owners(black_box(key)));
            }
        }
        let read = start.elapsed().as_nanos() / (32 * self.targets.len() as u128);

        let start = Instant::now();
        for owner in &self.owners {
            index.clear_owner(owner);
        }
        let clear = start.elapsed().as_nanos();
        assert!(self.targets.iter().all(|key| index.owners(key).is_empty()));
        [load, update, read, clear]
    }
}

fn main() {
    println!("owners targets index load_ns update_ns read_per_target_ns clear_ns");
    for (count, targets) in [(16, 16), (256, 256), (2048, 2048), (2048, 1)] {
        let fixture = Fixture::new(count, targets);
        fixture.sample::<Buckets>();
        fixture.sample::<Paired>();
        let mut samples = [Vec::new(), Vec::new()];
        for round in 0..9 {
            for i in [round % 2, 1 - round % 2] {
                samples[i].push(if i == 0 {
                    fixture.sample::<Buckets>()
                } else {
                    fixture.sample::<Paired>()
                });
            }
        }
        for (name, runs) in ["buckets", "paired"].into_iter().zip(samples) {
            print!("{count} {targets} {name}");
            for column in 0..4 {
                let mut values: Vec<_> = runs.iter().map(|run| run[column]).collect();
                values.sort_unstable();
                print!(" {}", values[values.len() / 2]);
            }
            println!();
        }
    }
}
