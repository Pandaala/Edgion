//! IP Radix Match - High-performance IP address matching with CIDR support
//!
//! This module provides cache-friendly radix trees for matching IPv4 and IPv6 addresses
//! against CIDR rules. It uses a two-phase approach:
//! 1. Insert CIDRs into path-compressed Patricia trees.
//! 2. [`IpRadixMatcherBuilder::build`] freezes them as LC-tries by default.
//!    Use [`IpRadixMatcherBuilder::build_with_strategy`] with [`FreezeStrategy::Patricia`]
//!    to retain the binary layout.
//!
//! # Features
//! - Cache-friendly flat memory layout
//! - Longest prefix matching for CIDR rules
//! - Separate trees for IPv4 and IPv6
//! - Group-name labels per CIDR (interned to compact `u16` IDs internally)
//! - Unified matcher that auto-detects IP version
//!
//! # Quick Start
//!
//! For a unified matcher supporting both IPv4 and IPv6:
//!
//! ```
//! use edgion_algo::matcher::radix_ip::IpRadixMatcher;
//! use std::net::IpAddr;
//!
//! let mut builder = IpRadixMatcher::builder();
//!
//! // Add IPv4 rules tagged with group names
//! builder.insert("192.168.0.0/16", "office").unwrap();
//! builder.insert("192.168.1.100/32", "blocklist").unwrap();
//!
//! // Add IPv6 rules
//! builder.insert("2001:db8::/32", "office").unwrap();
//! builder.insert("fe80::/10", "blocklist").unwrap();
//!
//! let matcher = builder.build().unwrap();
//!
//! // Match any IP address; returns the group name of the longest-prefix match.
//! let ipv4: IpAddr = "192.168.1.50".parse().unwrap();
//! assert_eq!(matcher.matched_group(&ipv4), Some("office"));
//!
//! let ipv6: IpAddr = "2001:db8::1".parse().unwrap();
//! assert_eq!(matcher.matched_group(&ipv6), Some("office"));
//! ```
//!
//! # IPv4 Only Example
//!
//! For IPv4-only matching, the low-level `IpV4RadixBuilder` carries interned
//! `u16` label IDs rather than group-name strings. Callers using the raw
//! builder are expected to maintain their own ID -> name table (the unified
//! `IpRadixMatcher` does this for you).
//!
//! ```
//! use edgion_algo::matcher::radix_ip::IpV4RadixBuilder;
//! use std::net::Ipv4Addr;
//!
//! let mut builder = IpV4RadixBuilder::new();
//! builder.insert("192.168.0.0/16", 1).unwrap();      // group #1
//! builder.insert("192.168.1.100/32", 2).unwrap();    // group #2
//!
//! let tree = builder.freeze().unwrap();
//!
//! let ip1: u32 = Ipv4Addr::new(192, 168, 1, 50).into();
//! assert_eq!(tree.match_ip(ip1), Some(1));
//!
//! let ip2: u32 = Ipv4Addr::new(192, 168, 1, 100).into();
//! assert_eq!(tree.match_ip(ip2), Some(2)); // More specific rule wins
//! ```
//!
//! # Return Values
//!
//! - `IpRadixMatcher::matched_group(&ip)` returns `Option<&str>` — the group
//!   name of the longest-prefix-matching rule, or `None` if no rule covers the
//!   address.
//! - The low-level `FrozenIpV4RadixTree::match_ip` / `FrozenIpV6RadixTree::match_ip`
//!   return `Option<u16>` — the interned label ID (`0` is reserved as the
//!   "no label" sentinel and is never returned).
//!
//! # Longest Prefix Matching
//!
//! When multiple rules match, the most specific (longest prefix) rule wins:
//!
//! ```
//! use edgion_algo::matcher::radix_ip::IpV4RadixBuilder;
//! use std::net::Ipv4Addr;
//!
//! let mut builder = IpV4RadixBuilder::new();
//! builder.insert("10.0.0.0/8", 1).unwrap();          // Broad: group #1
//! builder.insert("10.1.0.0/16", 2).unwrap();         // Specific: group #2
//! builder.insert("10.1.1.0/24", 3).unwrap();         // Most specific: group #3
//!
//! let tree = builder.freeze().unwrap();
//!
//! let ip1: u32 = Ipv4Addr::new(10, 1, 1, 50).into();
//! assert_eq!(tree.match_ip(ip1), Some(3));  // Matches /24 (most specific)
//!
//! let ip2: u32 = Ipv4Addr::new(10, 1, 2, 50).into();
//! assert_eq!(tree.match_ip(ip2), Some(2)); // Matches /16
//!
//! let ip3: u32 = Ipv4Addr::new(10, 2, 1, 50).into();
//! assert_eq!(tree.match_ip(ip3), Some(1));  // Matches /8
//! ```

mod binary;
pub mod builder_v4;
pub mod builder_v6;
pub mod error;
pub mod frozen_v4;
pub mod frozen_v6;
mod lc_trie;
pub mod matcher;
pub mod types;

pub use builder_v4::IpV4RadixBuilder;
pub use builder_v6::IpV6RadixBuilder;
pub use error::IpRadixError;
pub use frozen_v4::FrozenIpV4RadixTree;
pub use frozen_v6::FrozenIpV6RadixTree;
pub use matcher::{FreezeStrategy, IpRadixMatcher, IpRadixMatcherBuilder};
pub use types::IpCidr;
