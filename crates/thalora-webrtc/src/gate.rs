//! SSRF- and privacy-enforcing [`rtci_host::NetGate`] for Thalora WebRTC.
//!
//! Every ICE server URL, resolved address, remote candidate, outbound UDP/TCP
//! packet, local socket bind, mDNS multicast socket, and network-interface
//! enumeration in `rtci-host` passes through [`ThaloraNetGate`] before any OS
//! socket operation is permitted.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ipnetwork::{IpNetwork, Ipv4Network, Ipv6Network};
use rtci_host::{Direction, Host, NetGate, Reach, ReachKind, Verdict};
use serde::{Deserialize, Serialize};
use tracing::debug;

/// Whether `THALORA_ALLOW_LOOPBACK=1` (or `true`) is active.
///
/// Mirrors `thalora::engine::security::loopback_override_enabled`: requires a
/// debug build or the `test-hooks` Cargo feature so production release builds
/// never accidentally honor the override.
pub fn loopback_override_enabled() -> bool {
    cfg!(any(debug_assertions, feature = "test-hooks"))
        && std::env::var("THALORA_ALLOW_LOOPBACK").is_ok_and(|v| v == "1" || v == "true")
}

/// True for loopback addresses (`127.0.0.0/8`, `::1`, or IPv4-mapped loopback).
pub fn is_loopback_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

/// Returns `true` if `port` is a privileged port (`< 1024`) outside the
/// standard DNS/HTTP/HTTPS ports (`53`, `80`, `443`) commonly used by
/// STUN/TURN deployments.
pub fn is_restricted_port(port: u16) -> bool {
    port < 1024 && !matches!(port, 53 | 80 | 443)
}

/// Security and privacy policy enforced by [`ThaloraNetGate`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThaloraWebRtcPolicy {
    /// Permit loopback addresses (`127.0.0.0/8`, `::1`, `localhost`, `*.localhost`).
    pub allow_loopback: bool,
    /// Permit RFC 1918, CGNAT, link-local (including cloud metadata `169.254.169.254`),
    /// ULA, multicast, and other non-public IP ranges.
    pub allow_private_ips: bool,
    /// Permit outbound connections to privileged ports `< 1024` outside `53/80/443`.
    pub allow_restricted_ports: bool,
    /// Permit enumerating host network interfaces (host LAN candidates).
    /// Disabled by default for mDNS / local-IP privacy.
    pub allow_interface_enumeration: bool,
    /// Permit mDNS multicast binding (`0.0.0.0:5353`) and queries (`224.0.0.251:5353`).
    pub allow_mdns: bool,
}

impl ThaloraWebRtcPolicy {
    /// Strict SSRF-hardened default policy:
    /// - Blocks loopback, private, link-local, cloud metadata, ULA, and multicast IPs.
    /// - Blocks outbound connections to restricted ports `< 1024` outside `53/80/443`.
    /// - Disables host network-interface enumeration and mDNS for local-IP privacy.
    pub fn strict() -> Self {
        Self {
            allow_loopback: false,
            allow_private_ips: false,
            allow_restricted_ports: false,
            allow_interface_enumeration: false,
            allow_mdns: false,
        }
    }

    /// Strict policy that additionally enables `allow_loopback` when
    /// `THALORA_ALLOW_LOOPBACK=1` is set in a debug or `test-hooks` build.
    pub fn from_env() -> Self {
        let mut policy = Self::strict();
        if loopback_override_enabled() {
            policy.allow_loopback = true;
        }
        policy
    }

    /// Strict policy with loopback permitted (for local peer-to-peer tests or
    /// `THALORA_ALLOW_LOOPBACK=1`). Private LAN ranges, cloud metadata
    /// (`169.254.169.254`), restricted ports, and interface enumeration remain blocked.
    pub fn allow_loopback() -> Self {
        Self {
            allow_loopback: true,
            ..Self::strict()
        }
    }

    /// Permissive policy allowing all addresses, ports, interface enumeration,
    /// and mDNS. Intended only for trusted local/enterprise environments.
    pub fn allow_all() -> Self {
        Self {
            allow_loopback: true,
            allow_private_ips: true,
            allow_restricted_ports: true,
            allow_interface_enumeration: true,
            allow_mdns: true,
        }
    }
}

impl Default for ThaloraWebRtcPolicy {
    fn default() -> Self {
        Self::strict()
    }
}

/// Thalora's [`NetGate`] implementation enforcing SSRF protection and
/// interface-enumeration privacy for `rtci-host`.
#[derive(Clone, Debug)]
pub struct ThaloraNetGate {
    policy: ThaloraWebRtcPolicy,
    private_networks: Vec<IpNetwork>,
}

impl ThaloraNetGate {
    /// Build a new gate enforcing `policy`.
    pub fn new(policy: ThaloraWebRtcPolicy) -> Self {
        let private_networks = vec![
            // IPv4 non-public / SSRF-sensitive ranges
            IpNetwork::V4(Ipv4Network::new(Ipv4Addr::new(0, 0, 0, 0), 8).unwrap()), // Current network
            IpNetwork::V4(Ipv4Network::new(Ipv4Addr::new(10, 0, 0, 0), 8).unwrap()), // RFC 1918
            IpNetwork::V4(Ipv4Network::new(Ipv4Addr::new(100, 64, 0, 0), 10).unwrap()), // RFC 6598 CGNAT
            IpNetwork::V4(Ipv4Network::new(Ipv4Addr::new(169, 254, 0, 0), 16).unwrap()), // Link-local / cloud metadata
            IpNetwork::V4(Ipv4Network::new(Ipv4Addr::new(172, 16, 0, 0), 12).unwrap()),  // RFC 1918
            IpNetwork::V4(Ipv4Network::new(Ipv4Addr::new(192, 0, 0, 0), 24).unwrap()), // IETF protocol assignments
            IpNetwork::V4(Ipv4Network::new(Ipv4Addr::new(192, 168, 0, 0), 16).unwrap()), // RFC 1918
            IpNetwork::V4(Ipv4Network::new(Ipv4Addr::new(198, 18, 0, 0), 15).unwrap()), // Benchmarking
            IpNetwork::V4(Ipv4Network::new(Ipv4Addr::new(224, 0, 0, 0), 4).unwrap()),   // Multicast
            IpNetwork::V4(Ipv4Network::new(Ipv4Addr::new(240, 0, 0, 0), 4).unwrap()), // Reserved / broadcast
            // IPv6 non-public / SSRF-sensitive ranges
            IpNetwork::V6(Ipv6Network::new(Ipv6Addr::UNSPECIFIED, 128).unwrap()), // ::/128
            IpNetwork::V6(Ipv6Network::new(Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7).unwrap()), // fc00::/7 ULA
            IpNetwork::V6(
                Ipv6Network::new(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0), 10).unwrap(),
            ), // fe80::/10 Link-local
            IpNetwork::V6(Ipv6Network::new(Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0), 8).unwrap()), // ff00::/8 Multicast
        ];

        Self {
            policy,
            private_networks,
        }
    }

    /// Gate configured with [`ThaloraWebRtcPolicy::strict`].
    pub fn strict() -> Self {
        Self::new(ThaloraWebRtcPolicy::strict())
    }

    /// Gate configured with [`ThaloraWebRtcPolicy::from_env`].
    pub fn from_env() -> Self {
        Self::new(ThaloraWebRtcPolicy::from_env())
    }

    /// Gate configured with [`ThaloraWebRtcPolicy::allow_loopback`].
    pub fn allow_loopback() -> Self {
        Self::new(ThaloraWebRtcPolicy::allow_loopback())
    }

    /// Gate configured with [`ThaloraWebRtcPolicy::allow_all`].
    pub fn allow_all() -> Self {
        Self::new(ThaloraWebRtcPolicy::allow_all())
    }

    /// Active security policy.
    pub fn policy(&self) -> &ThaloraWebRtcPolicy {
        &self.policy
    }

    /// Evaluate whether `ip` is permitted under the active policy.
    pub fn check_ip(&self, ip: IpAddr) -> Verdict {
        // Unwrap IPv4-mapped IPv6 addresses (::ffff:a.b.c.d) so SSRF rules cannot
        // be bypassed with mapped literals.
        if let IpAddr::V6(v6) = ip {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return self.check_ip(IpAddr::V4(v4));
            }
            // Also unwrap RFC 6052 well-known NAT64 prefix 64:ff9b::/96.
            let segs = v6.segments();
            if segs[0] == 0x0064
                && segs[1] == 0xff9b
                && segs[2] == 0
                && segs[3] == 0
                && segs[4] == 0
                && segs[5] == 0
            {
                let embedded = Ipv4Addr::from(((segs[6] as u32) << 16) | (segs[7] as u32));
                return self.check_ip(IpAddr::V4(embedded));
            }
        }

        if is_loopback_ip(&ip) {
            if self.policy.allow_loopback {
                return Verdict::Allow;
            }
            return Verdict::Deny(format!(
                "SECURITY: WebRTC access to loopback address {ip} is blocked by Thalora SSRF policy"
            ));
        }

        if self.private_networks.iter().any(|net| net.contains(ip)) {
            if self.policy.allow_private_ips {
                return Verdict::Allow;
            }
            return Verdict::Deny(format!(
                "SECURITY: WebRTC access to internal/private address {ip} is blocked by Thalora SSRF policy"
            ));
        }

        Verdict::Allow
    }

    fn check_hostname(&self, host: &str) -> Verdict {
        let trimmed = host.trim().trim_matches(|c| c == '[' || c == ']');
        if trimmed.is_empty() {
            return Verdict::Deny("SECURITY: Empty WebRTC hostname is blocked".to_string());
        }

        if let Ok(ip) = trimmed.parse::<IpAddr>() {
            return self.check_ip(ip);
        }

        let lower = trimmed.trim_end_matches('.').to_ascii_lowercase();
        if lower == "localhost" || lower.ends_with(".localhost") {
            if self.policy.allow_loopback {
                return Verdict::Allow;
            }
            return Verdict::Deny(format!(
                "SECURITY: WebRTC access to loopback host '{host}' is blocked by Thalora SSRF policy"
            ));
        }

        if lower.ends_with(".local") {
            if self.policy.allow_mdns || self.policy.allow_private_ips {
                return Verdict::Allow;
            }
            return Verdict::Deny(format!(
                "SECURITY: WebRTC access to mDNS host '{host}' is blocked by Thalora privacy policy"
            ));
        }

        if lower == "metadata.google.internal" || lower.ends_with(".internal") {
            if self.policy.allow_private_ips {
                return Verdict::Allow;
            }
            return Verdict::Deny(format!(
                "SECURITY: WebRTC access to internal host '{host}' is blocked by Thalora SSRF policy"
            ));
        }

        // Public hostnames are allowed pre-DNS; `rtci-host` re-checks the resolved IP
        // via `ReachKind::IceServerResolved` before any socket send or dial.
        Verdict::Allow
    }
}

impl Default for ThaloraNetGate {
    fn default() -> Self {
        Self::strict()
    }
}

impl NetGate for ThaloraNetGate {
    fn decide(&self, reach: &Reach) -> Option<Verdict> {
        let verdict = match reach.kind {
            ReachKind::Mdns => {
                if self.policy.allow_mdns {
                    Verdict::Allow
                } else {
                    Verdict::Deny(
                        "SECURITY: WebRTC mDNS is disabled by Thalora privacy policy".to_string(),
                    )
                }
            }
            ReachKind::Bind => match &reach.host {
                Host::Ip(ip) => {
                    let unwrapped = match ip {
                        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(*ip),
                        IpAddr::V4(_) => *ip,
                    };
                    if unwrapped.is_unspecified() {
                        // Binding a local ephemeral socket on 0.0.0.0 / :: does not connect
                        // outbound; every outbound destination is checked via Direction::Connect.
                        Verdict::Allow
                    } else {
                        self.check_ip(unwrapped)
                    }
                }
                Host::Name(name) => Verdict::Deny(format!(
                    "SECURITY: WebRTC bind on hostname '{name}' is not permitted"
                )),
            },
            _ => {
                if reach.dir == Direction::Connect
                    && let Some(port) = reach.port
                    && !self.policy.allow_restricted_ports
                    && is_restricted_port(port)
                {
                    return Some(Verdict::Deny(format!(
                        "SECURITY: WebRTC connection to restricted port {port} is blocked by Thalora policy"
                    )));
                }

                match &reach.host {
                    Host::Ip(ip) => self.check_ip(*ip),
                    Host::Name(name) => self.check_hostname(name),
                }
            }
        };

        if !verdict.is_allow() {
            debug!(
                kind = reach.kind.as_str(),
                dir = reach.dir.as_str(),
                proto = reach.proto.as_str(),
                host = %reach.host,
                port = ?reach.port,
                verdict = ?verdict,
                "ThaloraNetGate denied WebRTC reach"
            );
        }

        Some(verdict)
    }

    fn interfaces(&self) -> Option<Verdict> {
        if self.policy.allow_interface_enumeration {
            Some(Verdict::Allow)
        } else {
            Some(Verdict::Deny(
                "SECURITY: WebRTC network interface enumeration is disabled by Thalora privacy policy"
                    .to_string(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use rtci_host::Proto;

    use super::*;

    fn connect_udp(ip: &str, port: u16) -> Reach {
        Reach::connect(
            ReachKind::RemoteCandidate,
            Proto::Udp,
            SocketAddr::new(ip.parse().unwrap(), port),
        )
    }

    #[test]
    fn strict_blocks_loopback_private_metadata_and_restricted_ports() {
        let gate = ThaloraNetGate::strict();

        // Loopback blocked
        assert!(
            !gate
                .decide(&connect_udp("127.0.0.1", 50000))
                .unwrap()
                .is_allow()
        );
        assert!(!gate.decide(&connect_udp("::1", 50000)).unwrap().is_allow());
        assert!(
            !gate
                .decide(&connect_udp("::ffff:127.0.0.1", 50000))
                .unwrap()
                .is_allow()
        );
        assert!(
            !gate
                .decide(&Reach::ice_server(Proto::Udp, "localhost", 3478))
                .unwrap()
                .is_allow()
        );

        // Cloud metadata & RFC 1918 & IPv6 ULA / link-local blocked
        for ip in [
            "169.254.169.254",
            "::ffff:169.254.169.254",
            "64:ff9b::169.254.169.254",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.10",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "fc00::1",
            "fe80::1",
        ] {
            assert!(
                !gate.decide(&connect_udp(ip, 50000)).unwrap().is_allow(),
                "strict policy must block {ip}"
            );
        }

        // Restricted ports (< 1024 outside 53/80/443) blocked even on public IPs
        for port in [0, 22, 25, 110, 445, 1023] {
            assert!(
                !gate
                    .decide(&connect_udp("198.51.100.10", port))
                    .unwrap()
                    .is_allow(),
                "strict policy must block restricted port {port}"
            );
        }

        // Public IPs on allowed ports (53, 80, 443, >= 1024) are permitted
        for port in [53, 80, 443, 1024, 3478, 5349, 50000] {
            assert!(
                gate.decide(&connect_udp("198.51.100.10", port))
                    .unwrap()
                    .is_allow(),
                "strict policy must allow public IP on port {port}"
            );
        }

        // Interface enumeration and mDNS denied for privacy
        assert!(!gate.interfaces().unwrap().is_allow());
        assert!(
            !gate
                .decide(&Reach::bind(
                    ReachKind::Mdns,
                    Proto::Udp,
                    IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                ))
                .unwrap()
                .is_allow()
        );
    }

    #[test]
    fn allow_loopback_permits_loopback_while_keeping_ssrf_blocks() {
        let gate = ThaloraNetGate::allow_loopback();

        // Loopback connect + bind allowed on unprivileged ports
        assert!(
            gate.decide(&connect_udp("127.0.0.1", 50000))
                .unwrap()
                .is_allow()
        );
        assert!(gate.decide(&connect_udp("::1", 50000)).unwrap().is_allow());
        assert!(
            gate.decide(&Reach::bind(
                ReachKind::Bind,
                Proto::Udp,
                IpAddr::V4(Ipv4Addr::LOCALHOST),
            ))
            .unwrap()
            .is_allow()
        );
        assert!(
            gate.decide(&Reach::ice_server(Proto::Udp, "localhost", 3478))
                .unwrap()
                .is_allow()
        );

        // Restricted port on loopback still blocked
        assert!(
            !gate
                .decide(&connect_udp("127.0.0.1", 22))
                .unwrap()
                .is_allow()
        );

        // Cloud metadata & RFC 1918 still blocked
        assert!(
            !gate
                .decide(&connect_udp("169.254.169.254", 80))
                .unwrap()
                .is_allow()
        );
        assert!(
            !gate
                .decide(&connect_udp("10.0.0.1", 50000))
                .unwrap()
                .is_allow()
        );

        // Interface enumeration still blocked
        assert!(!gate.interfaces().unwrap().is_allow());
    }

    #[test]
    fn allow_all_permits_everything() {
        let gate = ThaloraNetGate::allow_all();
        assert!(
            gate.decide(&connect_udp("127.0.0.1", 22))
                .unwrap()
                .is_allow()
        );
        assert!(
            gate.decide(&connect_udp("10.0.0.1", 445))
                .unwrap()
                .is_allow()
        );
        assert!(
            gate.decide(&connect_udp("169.254.169.254", 80))
                .unwrap()
                .is_allow()
        );
        assert!(gate.interfaces().unwrap().is_allow());
        assert!(
            gate.decide(&Reach::bind(
                ReachKind::Mdns,
                Proto::Udp,
                IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            ))
            .unwrap()
            .is_allow()
        );
    }
}
