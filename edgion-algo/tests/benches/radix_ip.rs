//! Run with `cargo bench -p edgion-algo --bench radix_ip`.
//! Build time includes parsing, insertion and freeze, excluding fixture generation.
//! Lookup percentiles describe 200 warmed batches of 256 queries each. Each sample
//! is the mean nanoseconds per query in that batch, not an individual latency.

use edgion_algo::matcher::radix_ip::IpRadixMatcher;
use std::hint::black_box;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Instant;

struct Sample {
    cidr: String,
    label: &'static str,
    hit: IpAddr,
    miss: IpAddr,
}

fn samples(shape: &str, count: u32) -> Vec<Sample> {
    // Multiplication by odd constants permutes the key space. Disjoint input
    // intervals supply reproducible sparse hits and misses without collisions.
    let v4 = |i: u32| Ipv4Addr::from(i.wrapping_mul(0x9e37_79b1));
    let v6 = |i: u32| {
        let high = match shape {
            "v6_sparse" => u64::from(i).wrapping_mul(0x9e37_79b9_7f4a_7c15),
            _ => 0x2001_0db8_0000_0000,
        };
        let low = match shape {
            "v6_dense" => u64::from(i),
            _ => u64::from(i).wrapping_mul(0xd1b5_4a32_d192_ed03),
        };
        Ipv6Addr::from((u128::from(high) << 64) | u128::from(low))
    };
    (1..=count)
        .map(|i| {
            let (hit, miss, len, label) = match shape {
                "v4_sparse" => (IpAddr::V4(v4(i)), IpAddr::V4(v4(i + count)), 32, "host"),
                "v6_sparse" | "v6_shared64" | "v6_dense" => (IpAddr::V6(v6(i)), IpAddr::V6(v6(i + count)), 128, "host"),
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

fn measure<T>(queries: &[IpAddr], lookup: impl Fn(&IpAddr) -> T) -> (f64, f64) {
    let mut times = [0.0; 200];
    for (batch, ns) in queries.as_chunks::<256>().0.iter().zip(&mut times) {
        let start = Instant::now();
        for ip in batch {
            black_box(lookup(black_box(ip)));
        }
        *ns = Instant::now().saturating_duration_since(start).as_nanos() as f64 / 256.0;
    }
    times.sort_unstable_by(f64::total_cmp);
    (times[99], times[197])
}

fn main() {
    println!("shape,count,build_ns,query,contains_p50_ns,contains_p99_ns,group_p50_ns,group_p99_ns");
    for shape in ["v4_sparse", "v6_sparse", "v6_shared64", "v6_dense", "dual_nested"] {
        for count in [100, 1_000, 10_000, 50_000] {
            let rules = samples(shape, count);
            let start = Instant::now();
            let mut builder = IpRadixMatcher::builder();
            for rule in &rules {
                builder
                    .insert(&rule.cidr, rule.label)
                    .expect("generated CIDRs are valid and unique");
            }
            let matcher = builder.build().expect("each shape has at least one valid rule");
            let build_ns = Instant::now().saturating_duration_since(start).as_nanos();

            for rule in &rules {
                assert_eq!(matcher.matched_group(&rule.hit), Some(rule.label));
                assert!(matcher.contains(&rule.hit));
                assert_eq!(matcher.matched_group(&rule.miss), None);
                assert!(!matcher.contains(&rule.miss));
            }
            for query in ["hit", "miss"] {
                // The stride is coprime to each count so every rule is visited.
                let queries: Vec<_> = (0..200 * 256)
                    .map(|i| {
                        let rule = &rules[i * 3571 % rules.len()];
                        if query == "hit" {
                            rule.hit
                        } else {
                            rule.miss
                        }
                    })
                    .collect();
                let (c50, c99) = measure(&queries, |ip| matcher.contains(ip));
                let (g50, g99) = measure(&queries, |ip| matcher.matched_group(ip));
                println!("{shape},{count},{build_ns},{query},{c50:.2},{c99:.2},{g50:.2},{g99:.2}");
            }
        }
    }
}
