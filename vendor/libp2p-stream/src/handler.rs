use std::{
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};

use futures::{
    channel::{mpsc, oneshot},
    StreamExt as _,
};
use libp2p_identity::PeerId;
use libp2p_swarm::{
    self as swarm,
    handler::{ConnectionEvent, DialUpgradeError, FullyNegotiatedInbound, FullyNegotiatedOutbound},
    ConnectionHandler, ConnectionId, Stream, StreamProtocol,
};

use crate::{shared::Shared, upgrade::Upgrade, OpenStreamError};

pub struct Handler {
    remote: PeerId,
    /// The exact connection this handler drives (TASK-280 local delta). Forwarded with every inbound
    /// stream so a caller can authorize the serve per connection, not merely per peer.
    connection: ConnectionId,
    shared: Arc<Mutex<Shared>>,

    receiver: mpsc::Receiver<NewStream>,
    pending_upgrade: Option<(
        StreamProtocol,
        oneshot::Sender<Result<Stream, OpenStreamError>>,
    )>,
}

impl Handler {
    pub(crate) fn new(
        remote: PeerId,
        connection: ConnectionId,
        shared: Arc<Mutex<Shared>>,
        receiver: mpsc::Receiver<NewStream>,
    ) -> Self {
        Self {
            shared,
            receiver,
            pending_upgrade: None,
            remote,
            connection,
        }
    }
}

impl ConnectionHandler for Handler {
    type FromBehaviour = Infallible;
    type ToBehaviour = Infallible;
    type InboundProtocol = Upgrade;
    type OutboundProtocol = Upgrade;
    type InboundOpenInfo = ();
    type OutboundOpenInfo = ();

    fn listen_protocol(&self) -> swarm::SubstreamProtocol<Self::InboundProtocol> {
        swarm::SubstreamProtocol::new(
            Upgrade {
                supported_protocols: Shared::lock(&self.shared).supported_inbound_protocols(),
            },
            (),
        )
    }

    fn poll(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<swarm::ConnectionHandlerEvent<Self::OutboundProtocol, (), Self::ToBehaviour>> {
        if self.pending_upgrade.is_some() {
            return Poll::Pending;
        }

        // A caller can time out while an earlier negotiation is in flight.
        // Skip abandoned requests before asking the swarm for a substream.
        // Bound each poll even when producers keep refilling the queue.
        for _ in 0..crate::shared::MAX_QUEUED_OPENS {
            let Poll::Ready(Some(new_stream)) = self.receiver.poll_next_unpin(cx) else {
                return Poll::Pending;
            };
            if new_stream.sender.is_canceled() {
                continue;
            }
            self.pending_upgrade = Some((new_stream.protocol.clone(), new_stream.sender));
            return Poll::Ready(swarm::ConnectionHandlerEvent::OutboundSubstreamRequest {
                protocol: swarm::SubstreamProtocol::new(
                    Upgrade {
                        supported_protocols: vec![new_stream.protocol],
                    },
                    (),
                ),
            });
        }
        // No Pending poll registered a waker when the whole batch was stale.
        cx.waker().wake_by_ref();
        Poll::Pending
    }

    fn on_behaviour_event(&mut self, event: Self::FromBehaviour) {
        libp2p_core::util::unreachable(event)
    }

    fn on_connection_event(
        &mut self,
        event: ConnectionEvent<Self::InboundProtocol, Self::OutboundProtocol>,
    ) {
        match event {
            ConnectionEvent::FullyNegotiatedInbound(FullyNegotiatedInbound {
                protocol: (stream, protocol),
                info: (),
            }) => {
                Shared::lock(&self.shared).on_inbound_stream(
                    self.remote,
                    self.connection,
                    stream,
                    protocol,
                );
            }
            ConnectionEvent::FullyNegotiatedOutbound(FullyNegotiatedOutbound {
                protocol: (stream, actual_protocol),
                info: (),
            }) => {
                let Some((expected_protocol, sender)) = self.pending_upgrade.take() else {
                    debug_assert!(
                        false,
                        "Negotiated an outbound stream without a back channel"
                    );
                    return;
                };
                debug_assert_eq!(expected_protocol, actual_protocol);

                let _ = sender.send(Ok(stream));
            }
            ConnectionEvent::DialUpgradeError(DialUpgradeError { error, info: () }) => {
                let Some((p, sender)) = self.pending_upgrade.take() else {
                    debug_assert!(
                        false,
                        "Received a `DialUpgradeError` without a back channel"
                    );
                    return;
                };

                let error = match error {
                    swarm::StreamUpgradeError::Timeout => {
                        OpenStreamError::Io(io::Error::from(io::ErrorKind::TimedOut))
                    }
                    swarm::StreamUpgradeError::Apply(v) => libp2p_core::util::unreachable(v),
                    swarm::StreamUpgradeError::NegotiationFailed => {
                        OpenStreamError::UnsupportedProtocol(p)
                    }
                    swarm::StreamUpgradeError::Io(io) => OpenStreamError::Io(io),
                };

                let _ = sender.send(Err(error));
            }
            _ => {}
        }
    }
}

/// Message from a [`Control`](crate::Control) to
/// a [`ConnectionHandler`] to negotiate a new outbound stream.
#[derive(Debug)]
pub(crate) struct NewStream {
    pub(crate) protocol: StreamProtocol,
    pub(crate) sender: oneshot::Sender<Result<Stream, OpenStreamError>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Control;
    use futures::Stream as _;
    use std::{future::Future, task::Waker};

    fn connected() -> (Control, Handler) {
        let peer = "12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN"
            .parse()
            .unwrap();
        let connection = ConnectionId::new_unchecked(1);
        let (dial, _rx) = mpsc::channel(0);
        let mut shared = Shared::new(dial);
        let receiver = shared.receiver(peer, connection);
        shared.on_connection_established(connection, peer);
        let shared = Arc::new(Mutex::new(shared));
        (
            Control::new(shared.clone()),
            Handler::new(peer, connection, shared, receiver),
        )
    }

    #[test]
    fn perf55_cancelled_opens_do_not_negotiate_ahead_of_a_live_request() {
        let (mut control, mut handler) = connected();
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..25 {
            let mut request = Box::pin(control.open_stream_on_connection(
                handler.remote,
                handler.connection,
                StreamProtocol::new("/expired"),
            ));
            assert!(request.as_mut().poll(&mut cx).is_pending());
            // Drop the future as a timeout does, before the next handler poll.
        }
        let live = StreamProtocol::new("/live");
        let mut request = Box::pin(control.open_stream_on_connection(
            handler.remote,
            handler.connection,
            live.clone(),
        ));
        assert!(request.as_mut().poll(&mut cx).is_pending());
        assert!(handler.poll(&mut cx).is_ready());
        assert_eq!(
            handler.pending_upgrade.as_ref().unwrap().0,
            live,
            "cancelled stream opened before live request"
        );
    }

    #[test]
    fn perf55_cloned_controls_share_one_bounded_queue_per_connection() {
        let (control, mut handler) = connected();
        let mut cx = Context::from_waker(Waker::noop());
        let mut active = Vec::new();
        let peer = handler.remote;
        let connection = handler.connection;
        for i in 0..256 {
            let mut clone = control.clone();
            let mut request = Box::pin(async move {
                let protocol = StreamProtocol::new("/burst");
                if i % 2 == 0 {
                    clone
                        .open_stream_on_connection(peer, connection, protocol)
                        .await
                } else {
                    clone.open_stream(peer, protocol).await
                }
            });
            match request.as_mut().poll(&mut cx) {
                Poll::Pending => active.push(request),
                Poll::Ready(Err(OpenStreamError::Io(e)))
                    if e.kind() == io::ErrorKind::WouldBlock => {}
                _ => panic!("a saturated queue must refuse excess requests explicitly"),
            }
        }
        assert_eq!(
            handler.receiver.size_hint().0,
            64,
            "clones expanded the queue"
        );
        assert_eq!(active.len(), 64);
        drop(active);
        assert!(handler.poll(&mut cx).is_pending());
        assert_eq!(handler.receiver.size_hint().0, 0);
    }
}
