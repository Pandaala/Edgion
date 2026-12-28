//! Shared IP / CIDR validation and IpRadixMatcher building helpers.
//! Used by HTTP and L4 IP-restriction plugins.

use std::borrow::Cow;
use std::collections::HashSet;
use std::net::IpAddr;

use crate::resources::edgion_config_data::{EdgionConfigDataRef, IpGroup};
use crate::resources::edgion_plugins::{AccessDecision, DefaultAction};
use edgion_algo::matcher::radix_ip::{matcher::MAX_LABELS, IpRadixError, IpRadixMatcher};

pub use crate::resources::common::group_name::validate_group_name;

/// Validate IP address or CIDR range format.
pub fn validate_ip_or_cidr(ip_str: &str) -> Result<(), String> {
    missing_host_prefix(ip_str).map(|_| ())
}

/// Validate the entry and return the prefix to append only for a bare address.
fn missing_host_prefix(ip_str: &str) -> Result<Option<u8>, String> {
    let Some((address, prefix)) = ip_str.split_once('/') else {
        let ip: IpAddr = ip_str.parse().map_err(|_| format!("Invalid IP address: {}", ip_str))?;
        return Ok(Some(if ip.is_ipv4() { 32 } else { 128 }));
    };
    if prefix.contains('/') {
        return Err(format!("Invalid CIDR format: {}", ip_str));
    }
    let ip: IpAddr = address
        .parse()
        .map_err(|_| format!("Invalid IP address in CIDR: {}", address))?;
    let prefix_len: u8 = prefix
        .parse()
        .map_err(|_| format!("Invalid prefix length in CIDR: {}", prefix))?;
    let max_prefix = if ip.is_ipv4() { 32 } else { 128 };
    if prefix_len > max_prefix {
        return Err(format!(
            "Prefix length {} exceeds maximum {} for {:?}",
            prefix_len, max_prefix, ip
        ));
    }
    Ok(None)
}

/// Preserve authored spelling for textual deduplication, including host bits.
fn validated_cidr(ip_str: &str) -> Result<Cow<'_, str>, String> {
    match missing_host_prefix(ip_str)? {
        Some(prefix) => Ok(Cow::Owned(format!("{ip_str}/{prefix}"))),
        None => Ok(Cow::Borrowed(ip_str)),
    }
}

/// Convert bare IP to CIDR form (`/32` for IPv4, `/128` for IPv6). Pass-through if already CIDR.
pub fn to_cidr_format(ip_str: &str) -> Result<String, String> {
    if ip_str.contains('/') {
        Ok(ip_str.to_string())
    } else {
        validated_cidr(ip_str).map(Cow::into_owned)
    }
}

/// Lightweight validation of an `IpGroup` list:
/// - name charset/length per K8s label-value rules
/// - name uniqueness within the list
/// - per-group `cidrs` non-empty
/// - each CIDR parses as IPv4/IPv6
/// - cross-group exact-duplicate CIDR detection (after normalisation)
///
/// Does NOT build a matcher. Suitable for admission-webhook hot path.
pub fn validate_groups_structure(groups: &[IpGroup]) -> Result<(), String> {
    if groups.is_empty() {
        return Err("group list is empty".to_string());
    }
    let mut seen_names: HashSet<&str> = HashSet::new();
    let mut seen_cidrs: HashSet<String> = HashSet::new();
    for g in groups {
        validate_group_name(&g.name)?;
        if !seen_names.insert(g.name.as_str()) {
            return Err(format!("duplicate group name '{}'", g.name));
        }
        if g.cidrs.is_empty() {
            return Err(format!("group '{}' has no cidrs", g.name));
        }
        for cidr in &g.cidrs {
            validate_ip_or_cidr(cidr).map_err(|e| format!("group '{}': {}", g.name, e))?;
            let norm = to_cidr_format(cidr).map_err(|e| format!("group '{}': {}", g.name, e))?;
            if !seen_cidrs.insert(norm.clone()) {
                return Err(format!("duplicate CIDR '{}' across groups", norm));
            }
        }
    }
    Ok(())
}

/// One skipped/invalid entry on the partial-good compilation path. `group` is the
/// group name (empty string for list-level problems); `cidr` is the offending CIDR
/// (None for group-level / list-level problems); `reason` is an English message.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EntryError {
    pub group: String,
    pub cidr: Option<String>,
    pub reason: String,
}

impl std::fmt::Display for EntryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.cidr {
            Some(c) => write!(f, "group '{}' cidr '{}': {}", self.group, c, self.reason),
            None if self.group.is_empty() => write!(f, "{}", self.reason),
            None => write!(f, "group '{}': {}", self.group, self.reason),
        }
    }
}

/// Join all entry errors for callers that need the complete, unbounded diagnostic.
/// Controller status uses its bounded condition formatter instead.
pub fn format_entry_errors(errors: &[EntryError]) -> String {
    errors.iter().map(|e| e.to_string()).collect::<Vec<_>>().join("; ")
}

/// Report skipped groups and CIDRs without building a matcher. The partial path
/// accepts empty lists, keeps first occurrences and reports label overflow once
/// per skipped group.
pub fn collect_entry_errors(groups: &[IpGroup]) -> Vec<EntryError> {
    visit_valid_entries(groups, |_, _| Ok(()))
}

/// Share all partial-good admission decisions without building a tree in the controller.
fn visit_valid_entries(
    groups: &[IpGroup],
    mut on_entry: impl FnMut(&str, &str) -> Result<(), IpRadixError>,
) -> Vec<EntryError> {
    let mut errors = Vec::new();
    let mut seen_names = HashSet::new();
    let mut seen_cidrs: HashSet<Cow<'_, str>> = HashSet::new();
    let mut labels_used = 0;
    for g in groups {
        if let Err(e) = validate_group_name(&g.name) {
            errors.push(EntryError {
                group: g.name.clone(),
                cidr: None,
                reason: format!("invalid group name: {}", e),
            });
            continue;
        }
        if !seen_names.insert(g.name.as_str()) {
            errors.push(EntryError {
                group: g.name.clone(),
                cidr: None,
                reason: "duplicate group name, group skipped".to_string(),
            });
            continue;
        }
        if g.cidrs.is_empty() {
            errors.push(EntryError {
                group: g.name.clone(),
                cidr: None,
                reason: "group has no cidrs".to_string(),
            });
            continue;
        }
        let mut has_label = false;
        for cidr in &g.cidrs {
            let norm = match validated_cidr(cidr) {
                Ok(n) => n,
                Err(e) => {
                    errors.push(EntryError {
                        group: g.name.clone(),
                        cidr: Some(cidr.clone()),
                        reason: format!("invalid CIDR: {}", e),
                    });
                    continue;
                }
            };
            if seen_cidrs.contains(&norm) {
                errors.push(EntryError {
                    group: g.name.clone(),
                    cidr: Some(cidr.clone()),
                    reason: "duplicate CIDR, dropped".to_string(),
                });
                continue;
            }

            // Match IpRadixMatcherBuilder::insert: intern a name only at its first
            // eligible CIDR, before the tree checks for equivalent prefixes.
            if !has_label {
                if labels_used == MAX_LABELS {
                    errors.push(EntryError {
                        group: g.name.clone(),
                        cidr: None,
                        reason: IpRadixError::TooManyGroups { max_labels: MAX_LABELS }.to_string(),
                    });
                    break;
                }
                labels_used += 1;
                has_label = true;
            }

            match on_entry(&norm, &g.name) {
                // Textually distinct host-bit or mapped aliases keep the first
                // terminal. The existing advisory checks only flag text duplicates.
                Ok(()) | Err(IpRadixError::DuplicateCidr { .. }) => {}
                Err(error) => errors.push(EntryError {
                    group: g.name.clone(),
                    cidr: Some(cidr.clone()),
                    reason: error.to_string(),
                }),
            }
            seen_cidrs.insert(norm);
        }
    }
    errors
}

/// Compile valid entries in the same order as controller validation. An empty or
/// all-invalid list must still yield an available matcher that matches nothing.
pub fn build_grouped_matcher_partial(groups: &[IpGroup]) -> (IpRadixMatcher, Vec<EntryError>) {
    let mut builder = IpRadixMatcher::builder();
    let mut errors = visit_valid_entries(groups, |cidr, group| builder.insert(cidr, group));
    let matcher = match builder.build() {
        Ok(matcher) => matcher,
        Err(IpRadixError::EmptyTree) => IpRadixMatcher::empty(),
        Err(error) => {
            errors.push(EntryError {
                group: String::new(),
                cidr: None,
                reason: format!("Failed to build IpRadixMatcher: {error}"),
            });
            IpRadixMatcher::empty()
        }
    };
    (matcher, errors)
}

/// Structural validation of an `EdgionConfigDataRef` list: each ref must carry a
/// non-blank `name`. Existence/type of the referenced resource is NOT checked here
/// (that is a runtime/status concern resolved against the live store). Safe for the
/// admission hot path.
pub fn validate_refs_structure(refs: &[EdgionConfigDataRef]) -> Result<(), String> {
    for r in refs {
        if r.name.trim().is_empty() {
            return Err("EdgionConfigData reference has empty name".to_string());
        }
    }
    Ok(())
}

/// Full build: run `validate_groups_structure` first, then construct the
/// matcher. Error messages are identical between the two paths for the
/// same invalid input.
pub fn build_grouped_matcher(groups: &[IpGroup]) -> Result<IpRadixMatcher, String> {
    validate_groups_structure(groups)?;
    let mut builder = IpRadixMatcher::builder();
    for g in groups {
        for cidr in &g.cidrs {
            let norm = to_cidr_format(cidr).map_err(|e| format!("group '{}': {}", g.name, e))?;
            builder
                .insert(&norm, &g.name)
                .map_err(|e| format!("group '{}': {}", g.name, e))?;
        }
    }
    builder
        .build()
        .map_err(|e| format!("Failed to build IpRadixMatcher: {}", e))
}

/// Ordered borrowed matcher evaluation shared by every IP restriction consumer.
/// `deny`/`allow` lazily visit canonical matchers in authored reference order.
/// `allow_mode` follows non-empty authored allowRefs, independently of availability:
/// an empty available allow union still denies every address as a whitelist miss.
pub fn evaluate_ip_access_multi<'deny, 'allow>(
    deny: impl IntoIterator<Item = &'deny IpRadixMatcher>,
    allow: impl IntoIterator<Item = &'allow IpRadixMatcher>,
    allow_mode: bool,
    default_action: &DefaultAction,
    ip: &IpAddr,
) -> AccessDecision {
    for d in deny {
        if let Some(g) = d.matched_group_arc(ip) {
            return AccessDecision::DenyByGroup(g);
        }
    }
    if allow_mode {
        for a in allow {
            if let Some(g) = a.matched_group_arc(ip) {
                return AccessDecision::AllowByGroup(g);
            }
        }
        return AccessDecision::DenyByWhitelistMiss;
    }
    AccessDecision::Default(default_action.clone())
}

#[cfg(test)]
#[path = "../../tests/unit/matcher/ip_cidr_helpers_test.rs"]
mod tests;
