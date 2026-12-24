//! Run with `cargo bench -p edgion-algo --bench radix_ip`.
//! Build time includes parsing, insertion and freeze, excluding fixture generation.
//! Lookup percentiles describe 200 warmed batches of 256 queries each. Each sample
//! is the mean nanoseconds per query in that batch, not an individual latency.

use edgion_algo::matcher::radix_ip::{FreezeStrategy, IpRadixMatcher};
use std::hint::black_box;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Instant;

struct Sample {
    cidr: String,
    label: &'static str,
    hit: IpAddr,
    miss: IpAddr,
}

// Odd multiplications and xor shifts are permutations, so disjoint input
// ranges still give disjoint hits and misses after pseudo-random mixing.
fn mix32(mut x: u32) -> u32 {
    x = (x ^ (x >> 16)).wrapping_mul(0x7feb_352d);
    x = (x ^ (x >> 15)).wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

fn mix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn samples(shape: &str, count: u32) -> Vec<Sample> {
    // Cluster hosts in 256 /16 or /64 pools. Each pool has at most
    // 7,813 distinct suffixes, including misses, at one million rules.
    let v4 = |i: u32| {
        Ipv4Addr::from(match shape {
            "v4_random" => mix32(i),
            "v4_clustered" => {
                let suffix = ((i >> 8) as u16).wrapping_mul(40503);
                0x0a00_0000 | ((i & 255) << 16) | u32::from(suffix ^ (suffix >> 7))
            }
            _ => i.wrapping_mul(0x9e37_79b1),
        })
    };
    let v6 = |i: u32| {
        let high = match shape {
            "v6_random" => mix64(u64::from(i)),
            "v6_clustered" => 0x2001_0db8_0000_0000 | u64::from(i & 255),
            "v6_sparse" => u64::from(i).wrapping_mul(0x9e37_79b9_7f4a_7c15),
            _ => 0x2001_0db8_0000_0000,
        };
        let low = match shape {
            "v6_random" => mix64(u64::from(i) + 0x9e37_79b9_7f4a_7c15),
            "v6_clustered" => mix64(u64::from(i >> 8)),
            "v6_dense" => u64::from(i),
            _ => u64::from(i).wrapping_mul(0xd1b5_4a32_d192_ed03),
        };
        Ipv6Addr::from((u128::from(high) << 64) | u128::from(low))
    };
    (1..=count)
        .map(|i| {
            let (hit, miss, len, label) = match shape {
                "v4_sparse" | "v4_random" | "v4_clustered" => {
                    (IpAddr::V4(v4(i)), IpAddr::V4(v4(i + count)), 32, "host")
                }
                "v6_sparse" | "v6_random" | "v6_clustered" | "v6_shared64" | "v6_dense" => {
                    (IpAddr::V6(v6(i)), IpAddr::V6(v6(i + count)), 128, "host")
                }
                "dual_nested" => {
                    // Pair each subnet with one host. Adjacent odd subnets stay empty.
                    let group = ((i - 1) / 4) * 2;
                    let subnet = i % 2 == 1;
                    let label = if subnet { "subnet" } else { "host" };
                    let suffix = if subnet { 0 } else { 1 };
                    if (i - 1) % 4 < 2 {
                        let ip = 0x0a00_0000 | (group << 8) | suffix;
                        (
                            Ipv4Addr::from(ip).into(),
                            Ipv4Addr::from(ip ^ (1 << 8)).into(),
                            if subnet { 24 } else { 32 },
                            label,
                        )
                    } else {
                        let ip = (0x2001_0db8_u128 << 96) | (u128::from(group) << 64) | u128::from(suffix);
                        (
                            Ipv6Addr::from(ip).into(),
                            Ipv6Addr::from(ip ^ (1 << 64)).into(),
                            if subnet { 64 } else { 128 },
                            label,
                        )
                    }
                }
                _ => unreachable!("only the benchmark shapes below are used"),
            };
            Sample {
                cidr: format!("{hit}/{len}"),
                label,
                hit,
                miss,
            }
        })
        .collect()
}

const BATCHES: usize = 200;
const BATCH_SIZE: usize = 256;
const QUERIES: usize = BATCHES * BATCH_SIZE;

fn queries(shape: &str, rules: &[Sample], hits: usize) -> Vec<IpAddr> {
    // Restart the coprime stride for each outcome so the hit rate cannot
    // select a subset of rule classes in the interleaved dual-stack fixture.
    let sample = |i: usize| &rules[i * 3571 % rules.len()];
    let mut ips: Vec<_> = (0..hits)
        .map(|i| sample(i).hit)
        .chain((0..QUERIES - hits).map(|i| sample(i).miss))
        .collect();
    if hits != 0 && hits != QUERIES {
        let distinct = ips[..hits].iter().collect::<std::collections::HashSet<_>>();
        assert_eq!(distinct.len(), hits.min(rules.len()));
        if shape == "dual_nested" {
            let mut classes = [0; 4];
            for i in 0..hits {
                let rule = sample(i);
                classes[2 * usize::from(rule.hit.is_ipv6()) + usize::from(rule.label == "host")] += 1;
            }
            assert_eq!(classes, [hits / 4; 4]);
        }
        // Deterministic Fisher-Yates shuffle, outside the timed section.
        for i in (1..ips.len()).rev() {
            let j = mix64(i as u64) % (i as u64 + 1);
            ips.swap(i, j as usize);
        }
    }
    ips
}

fn measure<T>(queries: &[IpAddr], lookup: impl Fn(&IpAddr) -> T) -> (f64, f64) {
    let mut times = [0.0; BATCHES];
    for (batch, ns) in queries.as_chunks::<BATCH_SIZE>().0.iter().zip(&mut times) {
        let start = Instant::now();
        for ip in batch {
            black_box(lookup(black_box(ip)));
        }
        *ns = Instant::now().saturating_duration_since(start).as_nanos() as f64 / BATCH_SIZE as f64;
    }
    times.sort_unstable_by(f64::total_cmp);
    (times[99], times[197])
}

fn main() {
    println!("strategy,shape,count,build_ns,query,contains_p50_ns,contains_p99_ns,group_p50_ns,group_p99_ns");
    for shape in [
        "v4_sparse",
        "v4_random",
        "v4_clustered",
        "v6_sparse",
        "v6_random",
        "v6_clustered",
        "v6_shared64",
        "v6_dense",
        "dual_nested",
    ] {
        for count in [100, 1_000, 10_000, 50_000, 100_000, 1_000_000] {
            // The nested fixture has a finite number of disjoint /24 pairs.
            if count > 50_000 && shape == "dual_nested" {
                continue;
            }
            let rules = samples(shape, count);
            for strategy in [FreezeStrategy::Patricia, FreezeStrategy::LcTrie] {
                let start = Instant::now();
                let mut builder = IpRadixMatcher::builder();
                for rule in &rules {
                    builder
                        .insert(&rule.cidr, rule.label)
                        .expect("generated CIDRs are valid and unique");
                }
                let matcher = builder
                    .build_with_strategy(strategy)
                    .expect("each shape has at least one valid rule");
                let build_ns = Instant::now().saturating_duration_since(start).as_nanos();

                for rule in &rules {
                    assert_eq!(matcher.matched_group(&rule.hit), Some(rule.label));
                    assert!(matcher.contains(&rule.hit));
                    assert_eq!(matcher.matched_group(&rule.miss), None);
                    assert!(!matcher.contains(&rule.miss));
                }
                for (query, hits) in [("hit", QUERIES), ("miss", 0), ("miss99", QUERIES / 100)] {
                    let queries = queries(shape, &rules, hits);
                    assert_eq!(queries.iter().filter(|ip| matcher.contains(ip)).count(), hits);
                    let (c50, c99) = measure(&queries, |ip| matcher.contains(ip));
                    let (g50, g99) = measure(&queries, |ip| matcher.matched_group(ip));
                    println!("{strategy:?},{shape},{count},{build_ns},{query},{c50:.2},{c99:.2},{g50:.2},{g99:.2}");
                }
            }
        }
    }
}
