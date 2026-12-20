//! Exercise the real identify filter, remote provider store and exact dial
//! transitions without opening sockets. Two concurrent attempts share a peer.
use super::*;
use libp2p::kad::store::RecordStore;

fn identity(n: u8) -> PeerId {
    PeerId::from_bytes(&[0, 1, n]).unwrap()
}

#[derive(Default)]
struct Attempt {
    connection: Option<ConnectionId>,
    receiver: Option<oneshot::Receiver<Result<AuthorizedConnection, String>>>,
    cancelled: bool,
    admitted: bool,
}

/// Low nibble selects the event, bit 4 selects the slot, high bits set the TTL.
pub fn peer_lifecycle(input: &[u8]) {
    let peer = identity(2);
    let relay = identity(3);
    let mut store = ReservedStore::new(identity(1), LocalLimits::default());
    // Stay ahead of add_provider's wall clock even in a slow sanitizer build.
    let mut now = Instant::now() + Duration::from_secs(3600);
    let mut deadlines = [None; 2];
    let mut pending = HashMap::new();
    let mut routes = HashMap::new();
    let mut slots = [Attempt::default(), Attempt::default()];
    for (index, &byte) in input.iter().take(64).enumerate() {
        let lane = usize::from((byte >> 4) & 1);
        let key = kad::RecordKey::new(&[lane as u8; 32]);
        let slot = &mut slots[lane];
        let op = byte & 15;
        match op {
            0..=4 => {
                let address: Multiaddr = [
                    "/ip4/8.8.8.8/tcp/443",
                    "/ip4/127.0.0.1/tcp/80",
                    "/ip4/10.0.0.1/tcp/80",
                    "/ip4/8.8.8.8/tcp/443/ip4/127.0.0.1/tcp/80",
                    "/dns4/localhost/tcp/80",
                ][usize::from(op)]
                .parse()
                .unwrap();
                let accepted =
                    identify_admitted_addresses(false, false, "scope", "scope", [address]);
                assert_eq!(
                    accepted.len(),
                    usize::from(op == 0),
                    "public referral policy"
                );
                if !accepted.is_empty() {
                    let until = now + Duration::from_secs(u64::from(byte >> 5) + 1);
                    let mut record = kad::ProviderRecord::new(key, peer, accepted);
                    record.expires = Some(until);
                    store.add_provider(record).unwrap();
                    deadlines[lane] = Some(until);
                }
            }
            5 => {
                now += Duration::from_secs(u64::from(byte >> 5) + 1);
                store.expire_remote(now);
                for deadline in &mut deadlines {
                    if deadline.is_some_and(|until| until <= now) {
                        *deadline = None;
                    }
                }
            }
            6 => {
                store.remove_provider(&key, &peer);
                deadlines[lane] = None;
            }
            7 if slot.connection.is_none() => {
                let id = ConnectionId::new_unchecked(index + 1);
                let (reply, receiver) = oneshot::channel();
                pending.insert(
                    id,
                    PendingExactDial::Active {
                        peer,
                        permitted_relays: BTreeSet::from([relay]),
                        reply,
                    },
                );
                slot.connection = Some(id);
                slot.receiver = Some(receiver);
            }
            8 => {
                if let Some(id) = slot.connection {
                    let expected = if slot.admitted {
                        ExactDialCancelTransition::Close
                    } else {
                        ExactDialCancelTransition::AwaitTerminal
                    };
                    assert_eq!(
                        apply_exact_dial_cancel(&mut pending, &mut routes, peer, id),
                        expected
                    );
                    slot.cancelled = true;
                    slot.admitted = false;
                }
            }
            9 => {
                slot.receiver = None;
            }
            10..=13 if !slot.admitted => {
                if let Some(id) = slot.connection {
                    let route = match op {
                        10 => ConnectionRoute::Direct,
                        11 => ConnectionRoute::Relayed { relay },
                        12 => ConnectionRoute::Relayed { relay: identity(4) },
                        _ => ConnectionRoute::RelayedUnknown,
                    };
                    let allowed = !slot.cancelled && slot.receiver.is_some() && op <= 11;
                    let decision =
                        apply_connection_established(&mut pending, &mut routes, peer, id, route);
                    assert_eq!(
                        matches!(decision, ConnectionEstablishedTransition::Keep),
                        allowed,
                        "exact route authorization"
                    );
                    if allowed {
                        let delivered =
                            slot.receiver.as_mut().unwrap().try_recv().unwrap().unwrap();
                        assert_eq!(delivered, AuthorizedConnection { id, route });
                        slot.admitted = true;
                    } else {
                        *slot = Attempt::default();
                    }
                }
            }
            14 | 15 => {
                if let Some(id) = slot.connection {
                    pending.remove(&id);
                    remove_connection_route(&mut routes, peer, id);
                    *slot = Attempt::default();
                }
            }
            _ => {}
        }
        let count = deadlines.iter().flatten().count();
        assert_eq!(store.remote_expiries.len(), count);
        assert_eq!(store.remote_providers.len(), count);
        for (i, deadline) in deadlines.iter().enumerate() {
            let records = store.providers(&kad::RecordKey::new(&[i as u8; 32]));
            assert_eq!(records.len(), usize::from(deadline.is_some()));
            if let Some(record) = records.first() {
                assert_eq!(record.expires, *deadline);
                assert_eq!(
                    record.addresses,
                    vec!["/ip4/8.8.8.8/tcp/443".parse::<Multiaddr>().unwrap()]
                );
            }
        }
        assert_eq!(
            pending.len(),
            slots
                .iter()
                .filter(|s| s.connection.is_some() && !s.admitted)
                .count()
        );
        let live = slots.iter().filter(|s| s.admitted).count();
        assert_eq!(routes.len(), usize::from(live != 0));
        assert_eq!(routes.get(&peer).map_or(0, HashMap::len), live);
        for s in &slots {
            if let Some(id) = s.connection {
                assert_eq!(
                    routes
                        .get(&peer)
                        .is_some_and(|group| group.contains_key(&id)),
                    s.admitted
                );
                assert_eq!(pending.contains_key(&id), !s.admitted);
            }
        }
    }
}
