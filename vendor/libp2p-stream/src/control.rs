use core::fmt;
use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};

use futures::{
    channel::{mpsc, oneshot},
    SinkExt as _, StreamExt as _,
};
use libp2p_identity::PeerId;
use libp2p_swarm::{ConnectionId, Stream, StreamProtocol};

use crate::{handler::NewStream, shared::Shared, AlreadyRegistered};

/// A (remote) control for opening new streams and registration of inbound protocols.
///
/// A [`Control`] can be cloned and thus allows for concurrent access.
#[derive(Clone)]
pub struct Control {
    shared: Arc<Mutex<Shared>>,
}

impl Control {
    pub(crate) fn new(shared: Arc<Mutex<Shared>>) -> Self {
        Self { shared }
    }

    /// Attempt to open a new stream for the given protocol and peer.
    ///
    /// In case we are currently not connected to the peer,
    /// we will attempt to make a new connection.
    ///
    /// ## Backpressure
    ///
    /// [`Control`]s support backpressure similarly to bounded channels:
    /// Each [`Control`] has a guaranteed slot for internal messages.
    /// A single control will always open one stream at a
    /// time which is enforced by requiring `&mut self`.
    ///
    /// This backpressure mechanism breaks if you clone [`Control`]s excessively.
    pub async fn open_stream(
        &mut self,
        peer: PeerId,
        protocol: StreamProtocol,
    ) -> Result<Stream, OpenStreamError> {
        tracing::debug!(%peer, "Requesting new stream");

        let mut new_stream_sender = Shared::lock(&self.shared).sender(peer);
        Self::request_stream(&mut new_stream_sender, protocol).await
    }

    /// Open a stream on one exact, already-established connection.
    ///
    /// The `(connection, peer)` association and that connection's sender are resolved while
    /// holding one [`Shared`] lock. A stale ID, an ID belonging to another peer, or a connection
    /// whose handler sender is gone returns [`io::ErrorKind::NotConnected`]. This method never
    /// chooses another connection, initiates a dial, or falls back to [`Self::open_stream`].
    pub async fn open_stream_on_connection(
        &mut self,
        peer: PeerId,
        connection: ConnectionId,
        protocol: StreamProtocol,
    ) -> Result<Stream, OpenStreamError> {
        tracing::debug!(%peer, %connection, "Requesting new stream on exact connection");

        let mut new_stream_sender =
            Shared::lock(&self.shared).sender_on_connection(peer, connection)?;
        Self::request_stream(&mut new_stream_sender, protocol).await
    }

    async fn request_stream(
        new_stream_sender: &mut mpsc::Sender<NewStream>,
        protocol: StreamProtocol,
    ) -> Result<Stream, OpenStreamError> {
        let (sender, receiver) = oneshot::channel();

        new_stream_sender
            .send(NewStream { protocol, sender })
            .await
            .map_err(|e| io::Error::new(io::ErrorKind::ConnectionReset, e))?;

        let stream = receiver
            .await
            .map_err(|e| io::Error::new(io::ErrorKind::ConnectionReset, e))??;

        Ok(stream)
    }

    /// Accept inbound streams for the provided protocol.
    ///
    /// To stop accepting streams, simply drop the returned [`IncomingStreams`] handle.
    pub fn accept(
        &mut self,
        protocol: StreamProtocol,
    ) -> Result<IncomingStreams, AlreadyRegistered> {
        self.accept_with_backlog(protocol, 0)
    }

    /// Accept a bounded burst of negotiated streams before the next listener poll.
    ///
    /// The single sender already has one slot. At most 24 extra slots are
    /// permitted per protocol, even for a larger request. On overflow the
    /// handler drops the new stream without blocking the swarm.
    pub fn accept_with_backlog(
        &mut self,
        protocol: StreamProtocol,
        extra_slots: usize,
    ) -> Result<IncomingStreams, AlreadyRegistered> {
        Shared::lock(&self.shared).accept(protocol, extra_slots)
    }
}

/// Errors while opening a new stream.
#[derive(Debug)]
#[non_exhaustive]
pub enum OpenStreamError {
    /// The remote does not support the requested protocol.
    UnsupportedProtocol(StreamProtocol),
    /// IO Error that occurred during the protocol handshake.
    Io(std::io::Error),
}

impl From<std::io::Error> for OpenStreamError {
    fn from(v: std::io::Error) -> Self {
        Self::Io(v)
    }
}

impl fmt::Display for OpenStreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpenStreamError::UnsupportedProtocol(p) => {
                write!(f, "failed to open stream: remote peer does not support {p}")
            }
            OpenStreamError::Io(e) => {
                write!(f, "failed to open stream: io error: {e}")
            }
        }
    }
}

impl std::error::Error for OpenStreamError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

/// A handle to inbound streams for a particular protocol.
///
/// Each item carries the exact [`ConnectionId`] the stream arrived on (TASK-280 local delta), so a
/// caller can authorize the serve per CONNECTION rather than per peer — the upstream item was only
/// `(PeerId, Stream)`, which cannot distinguish which of a peer's connections a stream opened on.
#[must_use = "Streams do nothing unless polled."]
pub struct IncomingStreams {
    receiver: mpsc::Receiver<(PeerId, ConnectionId, Stream)>,
}

impl IncomingStreams {
    pub(crate) fn new(receiver: mpsc::Receiver<(PeerId, ConnectionId, Stream)>) -> Self {
        Self { receiver }
    }
}

impl futures::Stream for IncomingStreams {
    type Item = (PeerId, ConnectionId, Stream);

    fn size_hint(&self) -> (usize, Option<usize>) {
        futures::Stream::size_hint(&self.receiver)
    }

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.receiver.poll_next_unpin(cx)
    }
}
