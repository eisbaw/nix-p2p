//! Coverage-guided fuzz target for LAN IP and multiaddr provenance classifiers:
//! `multiaddr_lan_provenance`, `ip_is_provably_private`, and `ip_is_lan_literal`.
//!
//! Invariants: never panics; every provably-private IP is a LAN literal; a
//! multiaddr containing `/p2p-circuit`, any `/dns*` hop, or any public IPv4
//! (such as `8.8.8.8`) NEVER classifies as `multiaddr_lan_provenance == true`.
#![no_main]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use fabric_libp2p::{ip_is_lan_literal, ip_is_provably_private, multiaddr_lan_provenance};
use libfuzzer_sys::fuzz_target;
use libp2p::multiaddr::Protocol;
use libp2p::Multiaddr;

fn oracle_provably_private(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168)
        }
        IpAddr::V6(v6) => (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

fn oracle_lan_literal(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            oracle_provably_private(ip) || o[0] == 127 || (o[0] == 169 && o[1] == 254)
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            oracle_provably_private(ip) || v6.is_loopback() || (s[0] & 0xffc0) == 0xfe80
        }
    }
}

fn check_ip(ip: &IpAddr) {
    let private = ip_is_provably_private(ip);
    let lan = ip_is_lan_literal(ip);
    if private {
        assert!(
            lan,
            "provably-private IP {ip} was not classified as LAN literal"
        );
    }
    assert_eq!(
        private,
        oracle_provably_private(ip),
        "ip_is_provably_private disagreed with RFC1918/ULA oracle for {ip}"
    );
    assert_eq!(
        lan,
        oracle_lan_literal(ip),
        "ip_is_lan_literal disagreed with LAN oracle for {ip}"
    );
}

fn check_multiaddr(addr: &Multiaddr) {
    let accepted = multiaddr_lan_provenance(addr);
    let mut has_circuit = false;
    let mut has_dns = false;
    let mut has_non_lan_ip = false;
    let mut ip_hops = 0usize;

    for comp in addr.iter() {
        match comp {
            Protocol::Ip4(v4) => {
                let ip = IpAddr::V4(v4);
                check_ip(&ip);
                ip_hops += 1;
                if !oracle_lan_literal(&ip) {
                    has_non_lan_ip = true;
                }
            }
            Protocol::Ip6(v6) => {
                let ip = IpAddr::V6(v6);
                check_ip(&ip);
                ip_hops += 1;
                if !oracle_lan_literal(&ip) {
                    has_non_lan_ip = true;
                }
            }
            Protocol::Dns(_) | Protocol::Dns4(_) | Protocol::Dns6(_) | Protocol::Dnsaddr(_) => {
                has_dns = true;
            }
            Protocol::P2pCircuit => {
                has_circuit = true;
            }
            _ => {}
        }
    }

    if accepted {
        assert!(!has_circuit, "accepted multiaddr with /p2p-circuit: {addr}");
        assert!(!has_dns, "accepted multiaddr with /dns*: {addr}");
        assert!(
            !has_non_lan_ip,
            "accepted multiaddr with non-LAN IP: {addr}"
        );
        assert_eq!(
            ip_hops, 1,
            "accepted multiaddr with {ip_hops} IP hops: {addr}"
        );
    }

    // Compound-bypass invariants: appending /p2p-circuit, /dns, or a public IPv4
    // (8.8.8.8) to ANY multiaddr must NEVER classify as LAN provenance.
    let mut with_circuit = addr.clone();
    with_circuit.push(Protocol::P2pCircuit);
    assert!(
        !multiaddr_lan_provenance(&with_circuit),
        "accepted multiaddr containing /p2p-circuit: {with_circuit}"
    );

    let mut with_dns = addr.clone();
    with_dns.push(Protocol::Dns("example.com".into()));
    with_dns.push(Protocol::Tcp(4001));
    assert!(
        !multiaddr_lan_provenance(&with_dns),
        "accepted multiaddr containing /dns: {with_dns}"
    );

    let mut with_public_v4 = addr.clone();
    with_public_v4.push(Protocol::Ip4(Ipv4Addr::new(8, 8, 8, 8)));
    with_public_v4.push(Protocol::Tcp(4001));
    assert!(
        !multiaddr_lan_provenance(&with_public_v4),
        "accepted multiaddr containing public IPv4 8.8.8.8: {with_public_v4}"
    );
}

fuzz_target!(|data: &[u8]| {
    if data.len() >= 4 {
        let v4 = Ipv4Addr::new(data[0], data[1], data[2], data[3]);
        check_ip(&IpAddr::V4(v4));
    }
    if data.len() >= 16 {
        let octets: [u8; 16] = data[..16].try_into().expect("16 bytes");
        check_ip(&IpAddr::V6(Ipv6Addr::from(octets)));
    }
    if let Ok(addr) = Multiaddr::try_from(data.to_vec()) {
        check_multiaddr(&addr);
    }
    if let Ok(s) = std::str::from_utf8(data) {
        if let Ok(addr) = s.parse::<Multiaddr>() {
            check_multiaddr(&addr);
        }
    }
});
