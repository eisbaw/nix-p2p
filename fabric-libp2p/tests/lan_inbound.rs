//! SEC-12. Exercise the receiving swarm with a client that has no outbound LAN guard.
//! The isolated routes set the source address independently of the listener address.

use fabric_libp2p::{Node, NodeConfig};
use futures::StreamExt;
use libp2p::{StreamProtocol, SwarmBuilder, kad, noise, swarm::SwarmEvent, tcp, yamux};
use std::{net::Ipv4Addr, time::Duration};
use tokio::net::{TcpListener, TcpStream};

async fn exercise(destination: Ipv4Addr, source: Ipv4Addr, confined: bool, allowed: bool) {
    // Fail if the namespace routes do not give an ordinary TCP dial the intended
    // provenance. Check it as seen by the receiving socket too.
    let probe = TcpListener::bind((destination, 0)).await.unwrap();
    let dial = TcpStream::connect(probe.local_addr().unwrap())
        .await
        .unwrap();
    assert_eq!(dial.local_addr().unwrap().ip(), source);
    assert_eq!(probe.accept().await.unwrap().1.ip(), source);

    let server = Node::start(
        NodeConfig::new([42; 32])
            .with_network_scope("lan-share.v1")
            .with_lan_confinement(confined),
    )
    .unwrap();
    server
        .handle
        .listen(format!("/ip4/{destination}/tcp/0").parse().unwrap())
        .await
        .unwrap();
    let addr = server.handle.listen_addrs().await.remove(0);
    let mut client = SwarmBuilder::with_new_identity()
        .with_tokio()
        .with_tcp(
            tcp::Config::default(),
            noise::Config::new,
            yamux::Config::default,
        )
        .unwrap()
        .with_behaviour(|key| {
            let id = key.public().to_peer_id();
            kad::Behaviour::with_config(
                id,
                kad::store::MemoryStore::new(id),
                kad::Config::new(StreamProtocol::new("/nix-p2p/lan-share.v1/kad/1.0.0")),
            )
        })
        .unwrap()
        .with_swarm_config(|config| config.with_idle_connection_timeout(Duration::from_secs(30)))
        .build();
    let peer = server.peer_id;
    client.behaviour_mut().add_address(&peer, addr);
    let key = kad::RecordKey::new(&[21u8; 32]);
    let value = b"lan admission canary".to_vec();
    // put_record_to leaves the client store empty, so GET must cross the wire.
    let put = client.behaviour_mut().put_record_to(
        kad::Record::new(key.clone(), value.clone()),
        std::iter::once(peer),
        kad::Quorum::One,
    );
    let mut get = None;
    let mut authenticated = false;
    loop {
        match client.select_next_some().await {
            SwarmEvent::ConnectionEstablished { peer_id, .. } if peer_id == peer => {
                authenticated = true;
            }
            SwarmEvent::ConnectionClosed { peer_id, .. } if peer_id == peer => {
                assert!(
                    authenticated && !allowed,
                    "unexpected disconnect from {source}"
                );
                assert!(!server.handle.is_connected(*client.local_peer_id()).await);
                assert_eq!(server.handle.get_record(key).await.unwrap(), None);
                return;
            }
            SwarmEvent::Behaviour(kad::Event::OutboundQueryProgressed {
                id,
                result: kad::QueryResult::PutRecord(Ok(_)),
                ..
            }) if id == put => {
                assert!(allowed, "non-LAN sender inserted a record");
                get = Some(client.behaviour_mut().get_record(key.clone()));
            }
            SwarmEvent::Behaviour(kad::Event::OutboundQueryProgressed {
                id,
                result: kad::QueryResult::GetRecord(Ok(kad::GetRecordOk::FoundRecord(found))),
                ..
            }) if Some(id) == get => {
                assert_eq!(found.peer, Some(peer));
                assert_eq!(found.record.value, value);
                return;
            }
            _ => {}
        }
    }
}

#[tokio::test]
#[ignore = "requires source routes from just referral-canaries"]
async fn security_sec12_scoped_kad_checks_inbound_source() {
    assert_eq!(std::env::var("ISOLATED_CANARIES").as_deref(), Ok("1"));
    let public = Ipv4Addr::new(1, 1, 1, 1);
    let listener = Ipv4Addr::new(10, 77, 0, 2);
    let private = Ipv4Addr::new(10, 77, 0, 3);
    let routed = Ipv4Addr::new(10, 77, 0, 4);
    for (destination, source, confined, allowed) in [
        (listener, public, false, true),
        (listener, public, true, false),
        (routed, private, true, true),
    ] {
        tokio::time::timeout(
            Duration::from_secs(10),
            exercise(destination, source, confined, allowed),
        )
        .await
        .unwrap_or_else(|_| panic!("missing Kademlia outcome from {source}, confined={confined}"));
    }
}

#[tokio::test]
#[ignore = "requires source routes from just referral-canaries"]
async fn security_sec92_autonat_cannot_redirect_dial_back_to_loopback() {
    use libp2p::autonat::{
        Behaviour, Config, Event, OutboundProbeError, OutboundProbeEvent, ResponseError,
    };
    assert_eq!(std::env::var("ISOLATED_CANARIES").as_deref(), Ok("1"));
    let canary = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = canary.local_addr().unwrap().port();
    let server = Node::start(NodeConfig::new([89; 32])).unwrap();
    server
        .handle
        .listen("/ip4/10.77.0.2/tcp/0".parse().unwrap())
        .await
        .unwrap();
    let addr = server.handle.listen_addrs().await.remove(0);
    let mut client = SwarmBuilder::with_new_identity()
        .with_tokio()
        .with_tcp(
            tcp::Config::default(),
            noise::Config::new,
            yamux::Config::default,
        )
        .unwrap()
        .with_behaviour(|key| {
            Behaviour::new(
                key.public().to_peer_id(),
                Config {
                    boot_delay: Duration::from_millis(100),
                    ..Config::default()
                },
            )
        })
        .unwrap()
        .build();
    client
        .behaviour_mut()
        .add_server(server.peer_id, Some(addr));
    client.behaviour_mut().probe_address(
        format!("/ip4/10.77.0.3/ip4/127.0.0.1/tcp/{port}")
            .parse()
            .unwrap(),
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                biased;
                result = canary.accept() => panic!("AutoNAT reached loopback: {result:?}"),
                event = client.select_next_some() => {
                    if let SwarmEvent::Behaviour(Event::OutboundProbe(OutboundProbeEvent::Error {peer,error,..})) = event {
                        assert_eq!(peer, Some(server.peer_id));
                        assert!(matches!(error, OutboundProbeError::Response(ResponseError::DialError)), "{error:?}");
                        return;
                    }
                }
            }
        }
    }).await.expect("missing AutoNAT dial-back response");
}

#[tokio::test]
#[ignore = "requires isolated loopback and public test address from just referral-canaries"]
async fn task281_confined_dial_stays_on_lan() {
    assert_eq!(std::env::var("ISOLATED_CANARIES").as_deref(), Ok("1"));
    let node = Node::start(NodeConfig::new([81; 32]).with_lan_confinement(true)).unwrap();
    // Reject the public address synchronously. Then prove the same node is
    // actively polling and can reach a LAN socket on this isolated interface.
    let public = TcpListener::bind("1.1.1.1:0").await.unwrap();
    let local = TcpListener::bind("10.77.0.4:0").await.unwrap();
    let address = |socket: &TcpListener| {
        let addr = socket.local_addr().unwrap();
        format!("/ip4/{}/tcp/{}", addr.ip(), addr.port())
            .parse()
            .unwrap()
    };
    assert!(node.handle.dial(address(&public)).await.is_err());
    node.handle.dial(address(&local)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), local.accept())
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(250), public.accept())
            .await
            .is_err()
    );
}
