// SPDX-License-Identifier: MPL-2.0
//! Network policy types for workflow-scoped network governance.

use crate::{CapabilityName, CapabilityRequest};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;

/// Network access mode for a workflow or step.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum NetworkAccessMode {
    /// No runtime-owned network restriction is requested.
    #[default]
    Any,
    /// Deny non-loopback egress while preserving loopback access.
    Loopback,
    /// Filter destinations using the HTTP adapter.
    Allowlist,
    /// Deny all egress.
    None,
    /// Allow only reviewed TLS destinations through the runtime proxy.
    Managed,
}

/// Local process and MCP sandboxes cannot filter individual destinations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "{}: use HTTP for destination filtering, none for no outbound access, or loopback for loopback only",
    Self::CODE
)]
pub struct UnsupportedNetworkAllowlist;

impl UnsupportedNetworkAllowlist {
    /// Stable diagnostic code shared by validation, preflight and dispatch.
    pub const CODE: &'static str = "network_allowlist_unsupported";
}

impl NetworkAccessMode {
    /// Reject the legacy HTTP allowlist before applying the local-only ceiling.
    /// Managed egress support must be checked separately.
    pub fn validate_local(self) -> Result<(), UnsupportedNetworkAllowlist> {
        match self {
            Self::Allowlist => Err(UnsupportedNetworkAllowlist),
            Self::Any | Self::Loopback | Self::None | Self::Managed => Ok(()),
        }
    }
}

/// Network policy attached to a workflow or step.
#[derive(Debug, Clone, Serialize, PartialEq, Eq, Default)]
pub struct NetworkPolicy {
    /// Network access mode.
    pub mode: NetworkAccessMode,
    /// Host allowlist metadata. Managed mode requires exact DNS names.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow_hosts: Vec<String>,
    /// Port allowlist metadata. Managed mode requires explicit ports.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow_ports: Vec<u16>,
    /// Whether TLS is required for remote destinations. Must be true in managed mode.
    pub tls_required: bool,
    /// Redirect limit for plugins that support redirects. Must be unset (zero) in managed mode.
    pub max_redirects: u32,
}

impl<'de> Deserialize<'de> for NetworkPolicy {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename = "NetworkPolicy")]
        struct RawNetworkPolicy {
            #[serde(default)]
            mode: NetworkAccessMode,
            #[serde(default)]
            allow_hosts: Vec<String>,
            #[serde(default)]
            allow_ports: Vec<u16>,
            #[serde(default)]
            tls_required: bool,
            #[serde(default)]
            max_redirects: u32,
        }

        let raw = RawNetworkPolicy::deserialize(deserializer)?;
        let policy = Self {
            mode: raw.mode,
            allow_hosts: raw.allow_hosts,
            allow_ports: raw.allow_ports,
            tls_required: raw.tls_required,
            max_redirects: raw.max_redirects,
        };
        policy.validate_managed().map_err(|error| {
            serde::de::Error::custom(format!("managed_egress_invalid: {error}"))
        })?;
        Ok(policy)
    }
}

impl NetworkPolicy {
    /// Checks the managed egress fields and returns an error if they are invalid.
    /// Other modes keep their existing field rules.
    pub fn validate_managed(&self) -> Result<(), String> {
        if self.mode != NetworkAccessMode::Managed {
            return Ok(());
        }
        if !(1..=32).contains(&self.allow_hosts.len()) {
            return Err("managed network allow_hosts must contain 1 to 32 names".into());
        }
        let mut hosts = BTreeSet::new();
        for host in &self.allow_hosts {
            if !is_managed_dns_name(host) {
                return Err(
                    "managed network allow_hosts must use lowercase ASCII DNS names".into(),
                );
            }
            if !hosts.insert(host) {
                return Err("managed network allow_hosts must be unique".into());
            }
        }
        if !(1..=8).contains(&self.allow_ports.len()) {
            return Err("managed network allow_ports must contain 1 to 8 ports".into());
        }
        let mut ports = BTreeSet::new();
        for &port in &self.allow_ports {
            if port == 0 {
                return Err("managed network allow_ports must use ports from 1 to 65535".into());
            }
            if !ports.insert(port) {
                return Err("managed network allow_ports must be unique".into());
            }
        }
        if !self.tls_required {
            return Err("managed network requires tls_required: true".into());
        }
        if self.max_redirects != 0 {
            return Err("managed network max_redirects must be omitted or zero".into());
        }
        Ok(())
    }

    /// Returns the reviewed destinations in DNS name, then numeric port order.
    /// Other modes and invalid policies have no managed destinations.
    pub fn managed_pairs(&self) -> Vec<(String, u16)> {
        if self.mode != NetworkAccessMode::Managed || self.validate_managed().is_err() {
            return Vec::new();
        }
        let mut pairs = Vec::with_capacity(self.allow_hosts.len() * self.allow_ports.len());
        for host in &self.allow_hosts {
            for port in &self.allow_ports {
                pairs.push((host.clone(), *port));
            }
        }
        pairs.sort_unstable();
        pairs
    }

    /// Projects each managed destination to one exact tunnel grant in capability order.
    /// Other modes have no tunnels. Invalid or rewritten destinations fail closed.
    pub fn tunnel_capabilities(&self) -> Result<Vec<CapabilityRequest>, String> {
        self.validate_managed()?;
        let mut requests = Vec::new();
        for (host, port) in self.managed_pairs() {
            let resource = format!("https://{host}:{port}");
            let request = CapabilityRequest::new(CapabilityName::Network, &resource, ["tunnel"])
                .map_err(|error| error.to_string())?;
            if request.resource != resource {
                return Err("managed_egress_invalid: noncanonical tunnel destination".into());
            }
            requests.push(request);
        }
        requests.sort_unstable();
        Ok(requests)
    }

    /// Returns true when the policy is the builtin default.
    pub fn is_default(&self) -> bool {
        self.mode == NetworkAccessMode::Any
            && self.allow_hosts.is_empty()
            && self.allow_ports.is_empty()
            && !self.tls_required
            && self.max_redirects == 0
    }

    /// Resolves the effective policy for one step.
    ///
    /// `mode` uses whole-policy replacement (step > workflow > global > builtin).
    /// A managed step uses only its sorted lists. Other modes merge lists with duplicates
    /// removed while preserving first-seen order. `tls_required` and
    /// `max_redirects` follow the most-specific replacement policy source.
    pub fn resolve(
        global: Option<&Self>,
        workflow: Option<&Self>,
        step: Option<&Self>,
    ) -> (Self, NetworkPolicySource) {
        if let Some(policy) = step.filter(|p| p.mode == NetworkAccessMode::Managed) {
            let mut effective = policy.clone();
            effective.allow_hosts.sort_unstable();
            effective.allow_ports.sort_unstable();
            return (effective, NetworkPolicySource::Step);
        }
        let (base, source) = if let Some(policy) = step {
            (policy, NetworkPolicySource::Step)
        } else if let Some(policy) = workflow {
            (policy, NetworkPolicySource::Workflow)
        } else if let Some(policy) = global {
            (policy, NetworkPolicySource::Global)
        } else {
            return (Self::default(), NetworkPolicySource::Builtin);
        };

        (
            Self {
                mode: base.mode,
                allow_hosts: merge_strings([
                    global.map(|p| p.allow_hosts.as_slice()),
                    workflow.map(|p| p.allow_hosts.as_slice()),
                    step.map(|p| p.allow_hosts.as_slice()),
                ]),
                allow_ports: merge_ports([
                    global.map(|p| p.allow_ports.as_slice()),
                    workflow.map(|p| p.allow_ports.as_slice()),
                    step.map(|p| p.allow_ports.as_slice()),
                ]),
                tls_required: base.tls_required,
                max_redirects: base.max_redirects,
            },
            source,
        )
    }
}

/// Checks an exact DNS name against the managed policy and CONNECT grammar.
pub fn is_managed_dns_name(host: &str) -> bool {
    let Some((_, final_label)) = host.rsplit_once('.') else {
        return false;
    };
    // URL parsers can treat a numeric final label as part of an IPv4 address.
    let numeric_final_label = final_label.bytes().all(|byte| byte.is_ascii_digit())
        || final_label
            .strip_prefix("0x")
            .is_some_and(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()));
    !numeric_final_label
        && host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
}

fn merge_strings<const N: usize>(levels: [Option<&[String]>; N]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut merged = Vec::new();
    for level in levels.into_iter().flatten() {
        for value in level {
            if seen.insert(value.clone()) {
                merged.push(value.clone());
            }
        }
    }
    merged
}

fn merge_ports<const N: usize>(levels: [Option<&[u16]>; N]) -> Vec<u16> {
    let mut seen = std::collections::BTreeSet::new();
    let mut merged = Vec::new();
    for level in levels.into_iter().flatten() {
        for port in level {
            if seen.insert(*port) {
                merged.push(*port);
            }
        }
    }
    merged
}

/// Source of an effective network policy.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPolicySource {
    /// Builtin default policy.
    Builtin,
    /// Policy loaded from `transist/settings.yaml`.
    Global,
    /// Top-level workflow policy.
    Workflow,
    /// Step-level workflow policy.
    Step,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_policy_local_support_is_distinct_from_parsing() {
        for name in ["none", "loopback", "any", "allowlist", "managed"] {
            let mode: NetworkAccessMode = serde_json::from_value(name.into()).unwrap();
            if name == "allowlist" {
                let err = mode.validate_local().unwrap_err();
                assert!(
                    err.to_string()
                        .starts_with("network_allowlist_unsupported:")
                );
            } else {
                mode.validate_local().unwrap();
            }
        }
    }

    fn policy(
        mode: NetworkAccessMode,
        allow_hosts: &[&str],
        allow_ports: &[u16],
        tls_required: bool,
        max_redirects: u32,
    ) -> NetworkPolicy {
        NetworkPolicy {
            mode,
            allow_hosts: allow_hosts.iter().map(|value| value.to_string()).collect(),
            allow_ports: allow_ports.to_vec(),
            tls_required,
            max_redirects,
        }
    }

    #[test]
    fn managed_contract_round_trips_example() {
        let authored = serde_json::json!({
            "mode": "managed",
            "allow_hosts": ["api.example.com"],
            "allow_ports": [443],
            "tls_required": true
        });
        let managed: NetworkPolicy = serde_json::from_value(authored.clone()).unwrap();
        assert_eq!(
            managed,
            policy(
                NetworkAccessMode::Managed,
                &["api.example.com"],
                &[443],
                true,
                0,
            )
        );
        let mut canonical = authored;
        canonical["max_redirects"] = 0.into();
        assert_eq!(serde_json::to_value(&managed).unwrap(), canonical);
        assert_eq!(
            serde_json::from_value::<NetworkPolicy>(canonical).unwrap(),
            managed,
        );
    }

    fn assert_invalid_managed(policy: &NetworkPolicy, field: &str) {
        let error = policy.validate_managed().unwrap_err();
        assert!(error.contains(field), "{error}");
        let encoded = serde_json::to_value(policy).unwrap();
        let error = serde_json::from_value::<NetworkPolicy>(encoded).unwrap_err();
        assert!(error.to_string().contains(field), "{error}");
    }

    #[test]
    fn managed_contract_rejects_invalid_host_names() {
        let long_label = format!("{}.example", "a".repeat(64));
        let label = "a".repeat(63);
        let long_name = format!("{label}.{label}.{label}.{label}");
        for host in [
            "",
            "localhost",
            "api..example",
            ".example",
            "api.example.",
            "-api.example",
            "api.example-",
            "API.example",
            "é.example",
            "api_test.example",
            "*.example",
            "https://api.example",
            "api.example:443",
            "api.example/path",
            "api%2eexample.com",
            " api.example",
            "api.\texample",
            "${{ inputs.host }}",
            "127.0.0.1",
            "127.1",
            "2130706433",
            "[::1]",
            "::1",
            "example.65535",
            "127.0x1",
            "example.0xdeadbeef",
            "example.0x",
            &long_label,
            &long_name,
        ] {
            let managed = policy(NetworkAccessMode::Managed, &[host], &[443], true, 0);
            assert_invalid_managed(&managed, "allow_hosts");
        }
    }

    #[test]
    fn managed_contract_checks_list_counts_and_duplicates() {
        let mut managed = policy(NetworkAccessMode::Managed, &[], &[], true, 0);
        assert_invalid_managed(&managed, "allow_hosts");
        managed.allow_hosts = vec!["api.example".into(); 2];
        assert_invalid_managed(&managed, "allow_hosts");
        managed.allow_hosts = (1..=33)
            .map(|index| format!("api-{index}.example"))
            .collect();
        assert_invalid_managed(&managed, "allow_hosts");
        managed.allow_hosts.truncate(32);
        let label = "a".repeat(63);
        managed.allow_hosts[0] = format!("{label}.{label}.{label}.{}", "a".repeat(61));
        assert_invalid_managed(&managed, "allow_ports");
        managed.allow_ports = vec![443, 443];
        assert_invalid_managed(&managed, "allow_ports");
        managed.allow_ports = vec![0];
        assert_invalid_managed(&managed, "allow_ports");
        managed.allow_ports = (1..=9).collect();
        assert_invalid_managed(&managed, "allow_ports");
        managed.allow_ports.truncate(8);
        managed.allow_ports[7] = u16::MAX;
        managed.validate_managed().unwrap();
        let encoded = serde_json::to_value(&managed).unwrap();
        assert_eq!(
            serde_json::from_value::<NetworkPolicy>(encoded.clone()).unwrap(),
            managed,
        );
        for invalid_port in [serde_json::json!(-1), serde_json::json!(65536)] {
            let mut authored = encoded.clone();
            authored["allow_ports"][0] = invalid_port;
            assert!(serde_json::from_value::<NetworkPolicy>(authored).is_err());
        }
    }

    #[test]
    fn managed_contract_requires_tls_and_no_redirect_limit() {
        let mut managed = policy(
            NetworkAccessMode::Managed,
            &["api.example"],
            &[443],
            false,
            0,
        );
        assert_invalid_managed(&managed, "tls_required");
        let mut authored = serde_json::to_value(&managed).unwrap();
        authored.as_object_mut().unwrap().remove("tls_required");
        let error = serde_json::from_value::<NetworkPolicy>(authored).unwrap_err();
        assert!(error.to_string().contains("tls_required"));
        managed.tls_required = true;
        managed.max_redirects = 1;
        assert_invalid_managed(&managed, "max_redirects");
    }

    #[test]
    fn managed_contract_preserves_legacy_wire_bytes_and_defaults() {
        let default: NetworkPolicy = serde_json::from_str("{}").unwrap();
        assert!(default.is_default());
        assert_eq!(
            serde_json::to_string(&default).unwrap(),
            r#"{"mode":"any","tls_required":false,"max_redirects":0}"#,
        );
        let legacy = concat!(
            r#"{"mode":"allowlist","allow_hosts":["localhost","127.0.0.1","localhost"],"#,
            r#""allow_ports":[80,80],"tls_required":false,"max_redirects":3}"#,
        );
        let legacy_policy: NetworkPolicy = serde_json::from_str(legacy).unwrap();
        legacy_policy.validate_managed().unwrap();
        assert_eq!(serde_json::to_string(&legacy_policy).unwrap(), legacy);
    }

    #[test]
    fn resolve_builtin_when_nothing_is_set() {
        let (policy, source) = NetworkPolicy::resolve(None, None, None);
        assert_eq!(source, NetworkPolicySource::Builtin);
        assert!(policy.is_default());
    }

    #[test]
    fn resolve_mode_uses_most_specific_level() {
        let global = policy(
            NetworkAccessMode::Loopback,
            &["global.example"],
            &[443],
            false,
            1,
        );
        let workflow = policy(
            NetworkAccessMode::Allowlist,
            &["workflow.example"],
            &[8443],
            true,
            3,
        );
        let step = policy(NetworkAccessMode::None, &["step.example"], &[9443], true, 5);

        let (policy, source) = NetworkPolicy::resolve(Some(&global), Some(&workflow), Some(&step));
        assert_eq!(source, NetworkPolicySource::Step);
        assert_eq!(policy.mode, NetworkAccessMode::None);
        assert!(policy.tls_required);
        assert_eq!(policy.max_redirects, 5);

        let (policy, source) = NetworkPolicy::resolve(Some(&global), Some(&workflow), None);
        assert_eq!(source, NetworkPolicySource::Workflow);
        assert_eq!(policy.mode, NetworkAccessMode::Allowlist);
        assert!(policy.tls_required);
        assert_eq!(policy.max_redirects, 3);
    }

    #[test]
    fn resolve_allow_lists_are_merged_across_all_levels() {
        let global = policy(
            NetworkAccessMode::Any,
            &["api.example.com", "auth.example.com"],
            &[80],
            false,
            0,
        );
        let workflow = policy(
            NetworkAccessMode::Allowlist,
            &["api.example.com", "internal.example.com"],
            &[80, 443],
            true,
            7,
        );
        let step = policy(
            NetworkAccessMode::Allowlist,
            &["step.example.com"],
            &[443, 8443],
            true,
            9,
        );

        let (policy, _) = NetworkPolicy::resolve(Some(&global), Some(&workflow), Some(&step));
        assert_eq!(
            policy.allow_hosts,
            vec![
                "api.example.com",
                "auth.example.com",
                "internal.example.com",
                "step.example.com"
            ]
        );
        assert_eq!(policy.allow_ports, vec![80, 443, 8443]);
    }

    #[test]
    fn is_default_false_when_any_metadata_is_present() {
        assert!(!policy(NetworkAccessMode::Any, &["api.example.com"], &[], false, 0).is_default());
        assert!(!policy(NetworkAccessMode::Any, &[], &[443], false, 0).is_default());
        assert!(!policy(NetworkAccessMode::Any, &[], &[], true, 0).is_default());
        assert!(!policy(NetworkAccessMode::Any, &[], &[], false, 1).is_default());
    }
}
