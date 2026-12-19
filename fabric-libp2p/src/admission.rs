//! Swarm-wide admission before protocol handlers are built. Track only live
//! connection IDs. The pinned libp2p-connection-limits 0.7 implementation retains
//! an empty map entry for every disconnected peer, so identity churn would
//! otherwise grow the admission state itself.
use std::collections::{HashMap, HashSet};
use std::task::{Context, Poll};

use libp2p::core::Endpoint;
use libp2p::core::transport::PortUse;
use libp2p::swarm::{
    ConnectionDenied, ConnectionId, FromSwarm, NetworkBehaviour, THandler, THandlerInEvent,
    THandlerOutEvent, ToSwarm, dummy,
};
use libp2p::{Multiaddr, PeerId};

const PENDING_PER_DIRECTION: usize = 64;
const ESTABLISHED: usize = 256;
const INCOMING: usize = 192; // Reserve 64 slots for local dials.
const PER_PEER: usize = 16; // Allow simultaneous direct, relay and upgrade paths.

#[derive(Default)]
pub struct Admission {
    incoming: HashSet<ConnectionId>,
    outgoing: HashSet<ConnectionId>,
    established: HashMap<ConnectionId, (PeerId, bool)>,
}

fn reserve(pending: &mut HashSet<ConnectionId>, id: ConnectionId) -> Result<(), ConnectionDenied> {
    if pending.len() >= PENDING_PER_DIRECTION {
        return Err(ConnectionDenied::new("too many pending handshakes"));
    }
    pending.insert(id);
    Ok(())
}

impl Admission {
    fn check(
        &self,
        peer: PeerId,
        inbound: bool,
    ) -> Result<dummy::ConnectionHandler, ConnectionDenied> {
        if self.established.len() >= ESTABLISHED
            || (inbound
                && self
                    .established
                    .values()
                    .filter(|(_, incoming)| *incoming)
                    .count()
                    >= INCOMING)
            || self
                .established
                .values()
                .filter(|(p, _)| *p == peer)
                .count()
                >= PER_PEER
        {
            return Err(ConnectionDenied::new("established connection limit"));
        }
        Ok(dummy::ConnectionHandler)
    }
}

/// AutoNAT v1 substitutes the first IP with the observed source. The TCP
/// transport uses the terminal IP. A second IP would bypass that binding.
pub(crate) fn unambiguous_destination(addr: &Multiaddr) -> bool {
    use libp2p::multiaddr::Protocol;
    !addr
        .iter()
        .skip(1)
        .any(|p| matches!(p, Protocol::Ip4(_) | Protocol::Ip6(_)))
}

impl NetworkBehaviour for Admission {
    type ConnectionHandler = dummy::ConnectionHandler;
    type ToSwarm = std::convert::Infallible;

    fn handle_pending_inbound_connection(
        &mut self,
        id: ConnectionId,
        _: &Multiaddr,
        _: &Multiaddr,
    ) -> Result<(), ConnectionDenied> {
        reserve(&mut self.incoming, id)
    }

    fn handle_pending_outbound_connection(
        &mut self,
        id: ConnectionId,
        _: Option<PeerId>,
        addresses: &[Multiaddr],
        _: Endpoint,
    ) -> Result<Vec<Multiaddr>, ConnectionDenied> {
        if !addresses.iter().all(unambiguous_destination) {
            return Err(ConnectionDenied::new("ambiguous multiaddr destination"));
        }
        reserve(&mut self.outgoing, id)?;
        Ok(Vec::new())
    }

    fn handle_established_inbound_connection(
        &mut self,
        _: ConnectionId,
        peer: PeerId,
        _: &Multiaddr,
        _: &Multiaddr,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        self.check(peer, true)
    }

    fn handle_established_outbound_connection(
        &mut self,
        _: ConnectionId,
        peer: PeerId,
        _: &Multiaddr,
        _: Endpoint,
        _: PortUse,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        self.check(peer, false)
    }

    fn on_swarm_event(&mut self, event: FromSwarm) {
        // Only commit once all sibling behaviours admitted this connection.
        match event {
            FromSwarm::ConnectionEstablished(e) => {
                self.incoming.remove(&e.connection_id);
                self.outgoing.remove(&e.connection_id);
                self.established
                    .insert(e.connection_id, (e.peer_id, e.endpoint.is_listener()));
            }
            FromSwarm::ConnectionClosed(e) => {
                self.established.remove(&e.connection_id);
            }
            FromSwarm::ListenFailure(e) => {
                self.incoming.remove(&e.connection_id);
            }
            FromSwarm::DialFailure(e) => {
                self.outgoing.remove(&e.connection_id);
            }
            _ => {}
        }
    }

    fn on_connection_handler_event(
        &mut self,
        _: PeerId,
        _: ConnectionId,
        event: THandlerOutEvent<Self>,
    ) {
        match event {}
    }

    fn poll(&mut self, _: &mut Context<'_>) -> Poll<ToSwarm<Self::ToSwarm, THandlerInEvent<Self>>> {
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libp2p::core::ConnectedPoint;
    use libp2p::swarm::{
        ConnectionClosed, ListenError, ListenFailure, behaviour::ConnectionEstablished,
    };

    #[test]
    fn security_sec27_failed_and_closed_connections_release_capacity() {
        let mut guard = Admission::default();
        let addr: Multiaddr = "/ip4/127.0.0.1/tcp/4001".parse().unwrap();
        let endpoint = ConnectedPoint::Listener {
            local_addr: addr.clone(),
            send_back_addr: addr.clone(),
        };
        for i in 1..=ESTABLISHED * 2 {
            let id = ConnectionId::new_unchecked(i);
            guard
                .handle_pending_inbound_connection(id, &addr, &addr)
                .unwrap();
            if i % 2 == 0 {
                guard.on_swarm_event(FromSwarm::ListenFailure(ListenFailure {
                    local_addr: &addr,
                    send_back_addr: &addr,
                    error: &ListenError::Aborted,
                    connection_id: id,
                    peer_id: None,
                }));
            } else {
                let peer = PeerId::random();
                guard
                    .handle_established_inbound_connection(id, peer, &addr, &addr)
                    .unwrap();
                guard.on_swarm_event(FromSwarm::ConnectionEstablished(ConnectionEstablished {
                    peer_id: peer,
                    connection_id: id,
                    endpoint: &endpoint,
                    failed_addresses: &[],
                    other_established: 0,
                }));
                assert_eq!(guard.established.len(), 1);
                guard.on_swarm_event(FromSwarm::ConnectionClosed(ConnectionClosed {
                    peer_id: peer,
                    connection_id: id,
                    endpoint: &endpoint,
                    cause: None,
                    remaining_established: 0,
                }));
            }
            assert!(guard.incoming.is_empty());
            assert!(guard.established.is_empty());
        }
    }

    #[test]
    fn security_sec27_incoming_saturation_leaves_outbound_capacity() {
        let mut guard = Admission::default();
        for i in 1..=INCOMING {
            guard
                .established
                .insert(ConnectionId::new_unchecked(i), (PeerId::random(), true));
        }
        let peer = PeerId::random();
        assert!(guard.check(peer, true).is_err());
        assert!(guard.check(peer, false).is_ok());
        for i in INCOMING + 1..=ESTABLISHED {
            guard
                .established
                .insert(ConnectionId::new_unchecked(i), (PeerId::random(), false));
        }
        assert!(guard.check(peer, false).is_err());
    }
}

#[cfg(test)]
mod egress_tests {
    use super::*;
    use libp2p::multiaddr::Protocol;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn security_egress_sec92_rejects_embedded_ips(
            source in any::<std::net::IpAddr>(),
            destination in any::<std::net::IpAddr>(),
            port in 1u16..=u16::MAX,
            quic in any::<bool>(),
        ) {
            let mut addr = Multiaddr::from(source);
            let mut direct = Multiaddr::from(destination);
            addr.push(Protocol::from(destination));
            for candidate in [&mut addr, &mut direct] {
                if quic {
                    candidate.push(Protocol::Udp(port));
                    candidate.push(Protocol::QuicV1);
                } else {
                    candidate.push(Protocol::Tcp(port));
                }
            }
            prop_assert!(unambiguous_destination(&direct));
            prop_assert!(!unambiguous_destination(&addr));
        }
    }
}
