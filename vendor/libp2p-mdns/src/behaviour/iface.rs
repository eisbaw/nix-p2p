// Copyright 2018 Parity Technologies (UK) Ltd.
//
// Permission is hereby granted, free of charge, to any person obtaining a
// copy of this software and associated documentation files (the "Software"),
// to deal in the Software without restriction, including without limitation
// the rights to use, copy, modify, merge, publish, distribute, sublicense,
// and/or sell copies of the Software, and to permit persons to whom the
// Software is furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS
// OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
// FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
// DEALINGS IN THE SOFTWARE.

mod dns;
mod query;

#[cfg(feature = "test-injection")]
pub(super) use query::additional_visits;

use std::{
    collections::VecDeque,
    future::Future,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    pin::Pin,
    sync::{Arc, RwLock},
    task::{Context, Poll},
    time::{Duration, Instant},
};

use futures::{SinkExt, StreamExt, channel::mpsc};
use libp2p_core::{Multiaddr, multiaddr::Protocol};
use libp2p_identity::PeerId;
use libp2p_swarm::ListenAddresses;
use socket2::{Domain, Socket, Type};

use self::{
    dns::{build_query, build_query_response, build_service_discovery_response},
    query::MdnsPacket,
};
use crate::{
    Config,
    behaviour::{socket::AsyncSocket, timer::Builder},
};

/// Initial interval for starting probe
const INITIAL_TIMEOUT_INTERVAL: Duration = Duration::from_millis(500);

/// One shared allowance per interface, independent of spoofable sender
/// addresses and query IDs. Refill on demand at eight packets per second.
#[derive(Debug)]
struct ReplyBudget {
    credit: Duration,
    updated: Instant,
}

impl ReplyBudget {
    const PACKET: Duration = Duration::from_millis(125);
    const BURST: Duration = Duration::from_secs(4);

    fn new(now: Instant) -> Self {
        Self {
            credit: Self::BURST,
            updated: now,
        }
    }

    fn available(&mut self, now: Instant) -> usize {
        self.credit = self
            .credit
            .saturating_add(now.duration_since(self.updated))
            .min(Self::BURST);
        self.updated = now;
        (self.credit.as_millis() / Self::PACKET.as_millis()) as usize
    }

    fn charge(&mut self, packets: usize) {
        self.credit -= Self::PACKET * packets as u32;
    }
}

#[cfg(feature = "test-injection")]
pub(super) fn query_burst_replies() -> [usize; 3] {
    // Exercise the real interface poll loop without a multicast socket. Do
    // not fire the periodic local discovery probe during these bursts.
    struct Quiet;
    let start = Instant::now();
    // One ordinary question may require multiple DNS packets. Check the
    // encoder's split point against the packet accounting used below.
    let mut budget = ReplyBudget::new(start);
    let addr: Multiaddr = "/ip4/192.168.1.1/tcp/9000".parse().unwrap();
    let packets = build_query_response(
        1,
        PeerId::random(),
        vec![&addr; dns::MAX_RECORDS_PER_PACKET + 1],
        Duration::from_secs(60),
    );
    assert_eq!(packets.len(), 2);
    budget.charge(packets.len());
    assert_eq!(budget.available(start), 30);
    impl Builder for Quiet {
        fn at(_: Instant) -> Self {
            Self
        }
        fn interval(_: Duration) -> Self {
            Self
        }
        fn interval_at(_: Instant, _: Duration) -> Self {
            Self
        }
    }
    impl futures::Stream for Quiet {
        type Item = ();
        fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<()>> {
            Poll::Pending
        }
    }
    #[derive(Default)]
    struct Mock {
        packets: VecDeque<Vec<u8>>,
        replies: usize,
    }
    impl AsyncSocket for Mock {
        fn from_std(_: UdpSocket) -> io::Result<Self> {
            unreachable!()
        }
        fn poll_read(
            &mut self,
            _: &mut Context<'_>,
            buf: &mut [u8],
        ) -> Poll<io::Result<(usize, SocketAddr)>> {
            let Some(packet) = self.packets.pop_front() else {
                return Poll::Pending;
            };
            buf[..packet.len()].copy_from_slice(&packet);
            Poll::Ready(Ok((packet.len(), "192.168.1.2:5353".parse().unwrap())))
        }
        fn poll_write(
            &mut self,
            _: &mut Context<'_>,
            packet: &[u8],
            to: SocketAddr,
        ) -> Poll<io::Result<()>> {
            assert!(to.ip().is_multicast());
            assert_eq!(packet[2] & 0x80, 0x80);
            self.replies += 1;
            Poll::Ready(Ok(()))
        }
    }
    let (query_response_sender, _rx) = mpsc::channel(1);
    let mut iface = InterfaceState {
        addr: "192.168.1.1".parse().unwrap(),
        recv_socket: Mock::default(),
        send_socket: Mock::default(),
        listen_addresses: Default::default(),
        query_response_sender,
        recv_buffer: [0; 4096],
        send_buffer: Default::default(),
        replies: ReplyBudget::new(start),
        fixed_now: Some(start),
        discovered: Default::default(),
        query_interval: Duration::from_secs(60),
        timeout: Quiet,
        multicast_addr: IpAddr::V4(crate::IPV4_MDNS_MULTICAST_ADDRESS),
        ttl: Duration::from_secs(60),
        probe_state: Default::default(),
        local_peer_id: PeerId::random(),
    };
    let ordinary = build_query();
    let mut meta = ordinary[..12].to_vec();
    meta.extend_from_slice(b"\x09_services\x07_dns-sd\x04_udp\x05local\0\0\x0c\0\x01");
    let mut cx = Context::from_waker(futures::task::noop_waker_ref());
    [(4, 0), (512, 0), (8, 500)].map(|(count, millis)| {
        iface.fixed_now = Some(start + Duration::from_millis(millis));
        let before = iface.send_socket.replies;
        for id in 0..count {
            let mut query = if id % 2 == 0 {
                ordinary.clone()
            } else {
                meta.clone()
            };
            query[..2].copy_from_slice(&(id as u16).to_be_bytes());
            iface.recv_socket.packets.push_back(query);
        }
        for _ in 0..=count {
            assert!(Pin::new(&mut iface).poll(&mut cx).is_pending());
            if iface.recv_socket.packets.is_empty() && iface.send_buffer.is_empty() {
                break;
            }
        }
        assert!(iface.recv_socket.packets.is_empty() && iface.send_buffer.is_empty());
        iface.send_socket.replies - before
    })
}

#[cfg(feature = "test-injection")]
pub(super) fn mixed_ptr_response(peers: [(PeerId, Multiaddr); 2]) -> Vec<(Multiaddr, Duration)> {
    use hickory_proto::op::Message;

    let [(first, a), (second, b)] = peers;
    let response = |peer, addr: &Multiaddr, ttl| {
        let packets = build_query_response(1, peer, vec![addr], Duration::from_secs(ttl));
        Message::from_vec(&packets[0]).unwrap()
    };
    let mut packet = response(first, &a, 10);
    let other = response(second, &b, 20);
    let mut repeated = packet.answers[0].clone();
    repeated.ttl = 90;
    packet.answers.extend(other.answers);
    packet.answers.push(repeated);
    packet.additionals.extend(other.additionals);
    packet.additionals.reverse();
    extract_test_response(packet)
}

#[cfg(feature = "test-injection")]
pub(super) fn repeated_ptr_response(
    peer: PeerId,
    addresses: &[Multiaddr],
    ttls: &[u32],
) -> Vec<(Multiaddr, Duration)> {
    use hickory_proto::op::Message;

    let packets =
        build_query_response(1, peer, addresses.iter().collect(), Duration::from_secs(60));
    assert_eq!(packets.len(), 1);
    let mut packet = Message::from_vec(&packets[0]).unwrap();
    assert_eq!(packet.answers.len(), 1);
    let template = packet.answers.pop().unwrap();
    for &ttl in ttls {
        let mut answer = template.clone();
        answer.ttl = ttl;
        packet.answers.push(answer);
    }
    extract_test_response(packet)
}

#[cfg(feature = "test-injection")]
fn extract_test_response(packet: hickory_proto::op::Message) -> Vec<(Multiaddr, Duration)> {
    let wire = packet.to_vec().unwrap();
    assert!(wire.len() <= 4096);
    let from = "192.168.1.2:5353".parse().unwrap();
    let Some(MdnsPacket::Response(response)) = MdnsPacket::new_from_bytes(&wire, from).unwrap()
    else {
        panic!("expected response");
    };
    let now = Instant::now();
    response
        .extract_discovered(now, PeerId::random())
        .map(|(id, addr, expiry)| {
            assert_eq!(
                addr.iter().last(),
                Some(libp2p_core::multiaddr::Protocol::P2p(id))
            );
            (addr, expiry.duration_since(now))
        })
        .collect()
}

#[derive(Debug, Clone)]
enum ProbeState {
    Probing(Duration),
    Finished(Duration),
}

impl Default for ProbeState {
    fn default() -> Self {
        ProbeState::Probing(INITIAL_TIMEOUT_INTERVAL)
    }
}

impl ProbeState {
    fn interval(&self) -> &Duration {
        match self {
            ProbeState::Probing(query_interval) => query_interval,
            ProbeState::Finished(query_interval) => query_interval,
        }
    }
}

/// An mDNS instance for a networking interface. To discover all peers when having multiple
/// interfaces an [`InterfaceState`] is required for each interface.
#[derive(Debug)]
pub(crate) struct InterfaceState<U, T> {
    /// Address this instance is bound to.
    addr: IpAddr,
    /// Receive socket.
    recv_socket: U,
    /// Send socket.
    send_socket: U,

    listen_addresses: Arc<RwLock<ListenAddresses>>,

    query_response_sender: mpsc::Sender<(PeerId, Multiaddr, Instant)>,

    /// Buffer used for receiving data from the main socket.
    /// RFC6762 discourages packets larger than the interface MTU, but allows sizes of up to 9000
    /// bytes, if it can be ensured that all participating devices can handle such large packets.
    /// For computers with several interfaces and IP addresses responses can easily reach sizes in
    /// the range of 3000 bytes, so 4096 seems sensible for now. For more information see
    /// [rfc6762](https://tools.ietf.org/html/rfc6762#page-46).
    recv_buffer: [u8; 4096],
    /// Buffers pending to send on the main socket.
    send_buffer: VecDeque<Vec<u8>>,
    replies: ReplyBudget,
    #[cfg(feature = "test-injection")]
    fixed_now: Option<Instant>,
    /// Discovery interval.
    query_interval: Duration,
    /// Discovery timer.
    timeout: T,
    /// Multicast address.
    multicast_addr: IpAddr,
    /// Discovered addresses.
    discovered: VecDeque<(PeerId, Multiaddr, Instant)>,
    /// TTL
    ttl: Duration,
    probe_state: ProbeState,
    local_peer_id: PeerId,
}

impl<U, T> InterfaceState<U, T>
where
    U: AsyncSocket,
    T: Builder + futures::Stream,
{
    /// Builds a new [`InterfaceState`].
    pub(crate) fn new(
        addr: IpAddr,
        config: Config,
        local_peer_id: PeerId,
        listen_addresses: Arc<RwLock<ListenAddresses>>,
        query_response_sender: mpsc::Sender<(PeerId, Multiaddr, Instant)>,
    ) -> io::Result<Self> {
        tracing::info!(address=%addr, "creating instance on iface address");
        let recv_socket = match addr {
            IpAddr::V4(addr) => {
                let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(socket2::Protocol::UDP))?;
                socket.set_reuse_address(true)?;
                #[cfg(unix)]
                socket.set_reuse_port(true)?;
                socket.bind(&SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 5353).into())?;
                socket.set_multicast_loop_v4(true)?;
                socket.set_multicast_ttl_v4(255)?;
                socket.join_multicast_v4(&crate::IPV4_MDNS_MULTICAST_ADDRESS, &addr)?;
                U::from_std(UdpSocket::from(socket))?
            }
            IpAddr::V6(_) => {
                let socket = Socket::new(Domain::IPV6, Type::DGRAM, Some(socket2::Protocol::UDP))?;
                socket.set_reuse_address(true)?;
                #[cfg(unix)]
                socket.set_reuse_port(true)?;
                socket.bind(&SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 5353).into())?;
                socket.set_multicast_loop_v6(true)?;
                // TODO: find interface matching addr.
                socket.join_multicast_v6(&crate::IPV6_MDNS_MULTICAST_ADDRESS, 0)?;
                U::from_std(UdpSocket::from(socket))?
            }
        };
        let bind_addr = match addr {
            IpAddr::V4(_) => SocketAddr::new(addr, 0),
            IpAddr::V6(_addr) => {
                // TODO: if-watch should return the scope_id of an address
                // as a workaround we bind to unspecified, which means that
                // this probably won't work when using multiple interfaces.
                // SocketAddr::V6(SocketAddrV6::new(addr, 0, 0, scope_id))
                SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
            }
        };
        let send_socket = U::from_std(UdpSocket::bind(bind_addr)?)?;

        // randomize timer to prevent all converging and firing at the same time.
        let query_interval = {
            let jitter = rand::random_range(0..100);
            config.query_interval + Duration::from_millis(jitter)
        };
        let multicast_addr = match addr {
            IpAddr::V4(_) => IpAddr::V4(crate::IPV4_MDNS_MULTICAST_ADDRESS),
            IpAddr::V6(_) => IpAddr::V6(crate::IPV6_MDNS_MULTICAST_ADDRESS),
        };
        Ok(Self {
            addr,
            recv_socket,
            send_socket,
            listen_addresses,
            query_response_sender,
            recv_buffer: [0; 4096],
            send_buffer: Default::default(),
            replies: ReplyBudget::new(Instant::now()),
            #[cfg(feature = "test-injection")]
            fixed_now: None,
            discovered: Default::default(),
            query_interval,
            timeout: T::interval_at(Instant::now(), INITIAL_TIMEOUT_INTERVAL),
            multicast_addr,
            ttl: config.ttl,
            probe_state: Default::default(),
            local_peer_id,
        })
    }

    pub(crate) fn reset_timer(&mut self) {
        tracing::trace!(address=%self.addr, probe_state=?self.probe_state, "reset timer");
        let interval = *self.probe_state.interval();
        self.timeout = T::interval(interval);
    }

    fn mdns_socket(&self) -> SocketAddr {
        SocketAddr::new(self.multicast_addr, 5353)
    }

    fn reply_allowance(&mut self) -> usize {
        #[cfg(feature = "test-injection")]
        if let Some(now) = self.fixed_now {
            return self.replies.available(now);
        }
        self.replies.available(Instant::now())
    }
}

impl<U, T> Future for InterfaceState<U, T>
where
    U: AsyncSocket,
    T: Builder + futures::Stream,
{
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();

        // Yield under continuous multicast traffic, including malformed packets.
        for _ in 0..32 {
            // 1st priority: Low latency: Create packet ASAP after timeout.
            if this.send_buffer.is_empty() && this.timeout.poll_next_unpin(cx).is_ready() {
                tracing::trace!(address=%this.addr, "sending query on iface");
                this.send_buffer.push_back(build_query());
                tracing::trace!(address=%this.addr, probe_state=?this.probe_state, "tick");

                // Stop to probe when the initial interval reach the query interval
                if let ProbeState::Probing(interval) = this.probe_state {
                    let interval = interval * 2;
                    this.probe_state = if interval >= this.query_interval {
                        ProbeState::Finished(this.query_interval)
                    } else {
                        ProbeState::Probing(interval)
                    };
                }

                this.reset_timer();
            }

            // 2nd priority: Keep local buffers small: Send packets to remote.
            if let Some(packet) = this.send_buffer.pop_front() {
                match this.send_socket.poll_write(cx, &packet, this.mdns_socket()) {
                    Poll::Ready(Ok(_)) => {
                        tracing::trace!(address=%this.addr, "sent packet on iface address");
                        continue;
                    }
                    Poll::Ready(Err(err)) => {
                        tracing::error!(address=%this.addr, "error sending packet on iface address {}", err);
                        continue;
                    }
                    Poll::Pending => {
                        this.send_buffer.push_front(packet);
                        return Poll::Pending;
                    }
                }
            }

            // 3rd priority: Keep local buffers small: Return discovered addresses.
            if this.query_response_sender.poll_ready_unpin(cx).is_ready()
                && let Some(discovered) = this.discovered.pop_front()
            {
                match this.query_response_sender.try_send(discovered) {
                    Ok(()) => {}
                    Err(e) if e.is_disconnected() => {
                        return Poll::Ready(());
                    }
                    Err(e) => {
                        this.discovered.push_front(e.into_inner());
                    }
                }

                continue;
            }

            // Backpressure before reading a second packet when the behaviour
            // channel is full. poll_ready_unpin registered our waker above.
            if !this.discovered.is_empty() {
                return Poll::Pending;
            }

            // 4th priority: Remote work: Answer incoming requests.
            match this
                .recv_socket
                .poll_read(cx, &mut this.recv_buffer)
                .map_ok(|(len, from)| MdnsPacket::new_from_bytes(&this.recv_buffer[..len], from))
            {
                Poll::Ready(Ok(Ok(Some(MdnsPacket::Query(query))))) => {
                    let allowance = this.reply_allowance();
                    if allowance == 0 {
                        continue;
                    }
                    tracing::trace!(
                        address=%this.addr,
                        remote_address=%query.remote_addr(),
                        "received query from remote address on address"
                    );

                    // Only send addresses that belong to this interface.
                    // This prevents advertising loopback or other interface addresses
                    // to peers that can't reach them.
                    let iface_ip = this.addr;
                    let read = this
                        .listen_addresses
                        .read()
                        .unwrap_or_else(|e| e.into_inner());
                    let relevant_addrs = read
                        .iter()
                        .filter(|multiaddr| addr_matches_interface(multiaddr, iface_ip))
                        .take(allowance * dns::MAX_RECORDS_PER_PACKET)
                        .collect();

                    let packets = build_query_response(
                        query.query_id(),
                        this.local_peer_id,
                        relevant_addrs,
                        this.ttl,
                    );
                    this.replies.charge(packets.len());
                    this.send_buffer.extend(packets);
                    continue;
                }
                Poll::Ready(Ok(Ok(Some(MdnsPacket::Response(response))))) => {
                    tracing::trace!(
                        address=%this.addr,
                        remote_address=%response.remote_addr(),
                        "received response from remote address on address"
                    );

                    this.discovered
                        .extend(response.extract_discovered(Instant::now(), this.local_peer_id));

                    // Stop probing when we have a valid response
                    if !this.discovered.is_empty() {
                        this.probe_state = ProbeState::Finished(this.query_interval);
                        this.reset_timer();
                    }
                    continue;
                }
                Poll::Ready(Ok(Ok(Some(MdnsPacket::ServiceDiscovery(disc))))) => {
                    if this.reply_allowance() == 0 {
                        continue;
                    }
                    this.replies.charge(1);
                    tracing::trace!(
                        address=%this.addr,
                        remote_address=%disc.remote_addr(),
                        "received service discovery from remote address on address"
                    );

                    this.send_buffer
                        .push_back(build_service_discovery_response(disc.query_id(), this.ttl));
                    continue;
                }
                Poll::Ready(Err(err)) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    // No more bytes available on the socket to read
                    continue;
                }
                Poll::Ready(Err(err)) => {
                    tracing::error!("failed reading datagram: {}", err);
                    return Poll::Ready(());
                }
                Poll::Ready(Ok(Err(err))) => {
                    tracing::debug!("Parsing mdns packet failed: {:?}", err);
                    continue;
                }
                Poll::Ready(Ok(Ok(None))) => continue,
                Poll::Pending => {}
            }

            return Poll::Pending;
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// Returns `true` if the first protocol component of `addr` is an IP address equal to
/// `iface_ip`.
///
/// Used when answering mDNS queries to advertise only the listening addresses that are
/// reachable on the interface the query arrived on, instead of every listening address.
fn addr_matches_interface(addr: &Multiaddr, iface_ip: IpAddr) -> bool {
    match addr.iter().next() {
        Some(Protocol::Ip4(v4)) => IpAddr::V4(v4) == iface_ip,
        Some(Protocol::Ip6(v6)) => IpAddr::V6(v6) == iface_ip,
        _ => false,
    }
}
