//! Coverage-guided twin of fabric-libp2p `fuzz::fuzz_multiaddr_lan_provenance`
//! over the BINARY multiaddr wire form (what identify/kad actually carry). An
//! ACCEPTED address carries no routable/CGNAT/wildcard IP, no DNS, no relay
//! circuit, and exactly one IP hop - re-derived here independently of the crate.
#![no_main]

use std::net::IpAddr;

use libfuzzer_sys::fuzz_target;
use libp2p::Multiaddr;
use libp2p::multiaddr::Protocol;

fn ip_is_lan(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || o[0] == 10
                || (o[0] == 172 && (16..=31).contains(&o[1]))
                || (o[0] == 192 && o[1] == 168)
                || (o[0] == 169 && o[1] == 254)
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            v6.is_loopback() || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80
        }
    }
}

fuzz_target!(|bytes: &[u8]| {
    let Ok(addr) = Multiaddr::try_from(bytes.to_vec()) else {
        return;
    };
    if !fabric_libp2p::multiaddr_lan_provenance(&addr) {
        return;
    }
    let mut ip_hops = 0;
    for comp in addr.iter() {
        match comp {
            Protocol::Ip4(v4) => {
                ip_hops += 1;
                assert!(ip_is_lan(&IpAddr::V4(v4)), "ACCEPTED non-LAN IPv4 in {addr}");
            }
            Protocol::Ip6(v6) => {
                ip_hops += 1;
                assert!(ip_is_lan(&IpAddr::V6(v6)), "ACCEPTED non-LAN IPv6 in {addr}");
            }
            Protocol::Dns(_) | Protocol::Dns4(_) | Protocol::Dns6(_) | Protocol::Dnsaddr(_) => {
                panic!("ACCEPTED a DNS hop in {addr}")
            }
            Protocol::P2pCircuit => panic!("ACCEPTED a relay circuit in {addr}"),
            _ => {}
        }
    }
    assert_eq!(ip_hops, 1, "ACCEPTED {addr} with {ip_hops} IP hops");
});
