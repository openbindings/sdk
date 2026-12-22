//! The grant's message bound, kept as the adapter's own decision (§2, §9.4).
//!
//! Outgoing messages are measured with [`check`] before they are queued, by the same
//! comparison tonic's encoder applies afterwards, so a request over the bound is never
//! handed to the transport.
//!
//! Incoming messages stay bounded by tonic's decoder, which refuses a length prefix over
//! the bound before reading the body. It reports that as a `Status` whose code a server
//! may also send, so the code cannot say which side decided. [`watch`] wraps the
//! transport so that each response body passes through, unchanged and unbuffered, a
//! reader of every message's 5-byte Length-Prefixed-Message header. The first header
//! announcing more than the bound is recorded in [`Overflow`], with its position: the
//! number of whole messages before it. tonic reads the same bytes in the same order and
//! cannot get past that header, but a frame can carry earlier messages with it, and
//! tonic decodes those first. So a status it yields after the record is the bound's only
//! once every earlier message has been yielded ([`Overflow::cause`]).
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, OnceLock},
    task::{Context, Poll, ready},
};

use http_body::{Body, Frame, SizeHint};
use prost::bytes::Bytes;
use tonic::codegen::{Service, http};

use crate::error::MessageBound;

/// gRPC's message prefix: a compressed flag, then a big-endian `u32` length.
const PREFIX: usize = 5;

/// `size` against the bound, compared as tonic compares it: equal to the bound fits.
pub(crate) fn check(size: usize, limit: usize) -> Result<(), MessageBound> {
    if size > limit {
        Err(MessageBound { size, limit })
    } else {
        Ok(())
    }
}

/// The first response message over the bound, and how many whole messages came before
/// it, once its prefix has passed the watch.
#[derive(Clone, Default)]
pub(crate) struct Overflow(Arc<OnceLock<Record>>);

struct Record {
    bound: MessageBound,
    /// Whole messages before the over-bound prefix.
    index: usize,
}

impl Overflow {
    /// The record, whatever its position. It names tonic's next status only where an
    /// earlier message cannot fail to decode (the call path's `WireDecoder`).
    pub(crate) fn get(&self) -> Option<MessageBound> {
        self.0.get().map(|record| record.bound)
    }

    /// The bound, if tonic's status after `yielded` messages is its refusal of the
    /// recorded prefix. With fewer yielded, tonic failed on an earlier message, which
    /// the bound did not decide; that status keeps the label it has without a record.
    pub(crate) fn cause(&self, yielded: usize) -> Option<MessageBound> {
        self.0
            .get()
            .filter(|record| record.index == yielded)
            .map(|record| record.bound)
    }
}

/// `inner` with its response bodies watched against `limit`. Used for one RPC (or one
/// reflection stream), so the record belongs to that stream.
pub(crate) fn watch<S>(inner: S, limit: usize) -> (Watched<S>, Overflow) {
    let overflow = Overflow::default();
    let watched = Watched {
        inner,
        limit,
        overflow: overflow.clone(),
    };
    (watched, overflow)
}

/// A transport whose response bodies are watched. Requests and readiness pass unchanged.
#[derive(Clone)]
pub(crate) struct Watched<S> {
    inner: S,
    limit: usize,
    overflow: Overflow,
}

impl<S, Req, Res> Service<http::Request<Req>> for Watched<S>
where
    S: Service<http::Request<Req>, Response = http::Response<Res>>,
    S::Future: Send + 'static,
    S::Error: 'static,
    Res: Send + 'static,
{
    type Response = http::Response<WatchedBody<Res>>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: http::Request<Req>) -> Self::Future {
        let response = self.inner.call(request);
        let prefixes = Prefixes::new(self.limit, self.overflow.clone());
        Box::pin(async move {
            let response = response.await?;
            Ok(response.map(|body| WatchedBody {
                body: Box::pin(body),
                prefixes,
            }))
        })
    }
}

/// A response body whose message prefixes are read as its data passes.
pub(crate) struct WatchedBody<B> {
    body: Pin<Box<B>>,
    prefixes: Prefixes,
}

impl<B: Body<Data = Bytes>> Body for WatchedBody<B> {
    type Data = Bytes;
    type Error = B::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, B::Error>>> {
        let this = self.get_mut();
        let frame = ready!(this.body.as_mut().poll_frame(cx));
        if let Some(Ok(frame)) = &frame
            && let Some(data) = frame.data_ref()
        {
            this.prefixes.read(data);
        }
        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

/// Follows the message framing of the passing bytes, holding at most one prefix.
struct Prefixes {
    limit: usize,
    overflow: Overflow,
    header: [u8; PREFIX],
    filled: usize,
    /// Body bytes of the current message still to pass.
    remaining: usize,
    /// Prefixes accepted within the bound: the position of the next message.
    accepted: usize,
    /// The framing is no longer followed: past a recorded overflow, or past a nonzero
    /// flag. This adapter negotiates no compression, and tonic refuses such a message
    /// on its flag, so that status is never the bound's and nothing is recorded. Also
    /// once `accepted` cannot count another message: nothing is recorded from then on,
    /// so no position is ever wrong.
    done: bool,
}

impl Prefixes {
    fn new(limit: usize, overflow: Overflow) -> Self {
        Self {
            limit,
            overflow,
            header: [0; PREFIX],
            filled: 0,
            remaining: 0,
            accepted: 0,
            done: false,
        }
    }

    fn read(&mut self, mut data: &[u8]) {
        while !self.done && !data.is_empty() {
            if self.remaining > 0 {
                let passed = self.remaining.min(data.len());
                self.remaining -= passed;
                data = &data[passed..];
                continue;
            }
            let taken = (PREFIX - self.filled).min(data.len());
            self.header[self.filled..self.filled + taken].copy_from_slice(&data[..taken]);
            self.filled += taken;
            data = &data[taken..];
            if self.filled < PREFIX {
                return;
            }
            self.filled = 0;
            let [flag, length @ ..] = self.header;
            let size = u32::from_be_bytes(length) as usize;
            if flag != 0 {
                self.done = true;
            } else if let Err(bound) = check(size, self.limit) {
                let _ = self.overflow.0.set(Record {
                    bound,
                    index: self.accepted,
                });
                self.done = true;
            } else if let Some(accepted) = self.accepted.checked_add(1) {
                self.accepted = accepted;
                self.remaining = size;
            } else {
                self.done = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::bytes::Buf as _;
    use std::collections::VecDeque;
    use tonic::{
        Code, Status, Streaming,
        codec::{Codec as _, DecodeBuf, Decoder},
    };
    use tonic_reflection::pb::v1::ServerReflectionResponse;

    fn message(flag: u8, body: &[u8]) -> Vec<u8> {
        let mut bytes = vec![flag];
        bytes.extend_from_slice(&u32::try_from(body.len()).expect("test body").to_be_bytes());
        bytes.extend_from_slice(body);
        bytes
    }

    /// Feeds `bytes` in chunks of `chunk` bytes and returns the record.
    fn watched(limit: usize, bytes: &[u8], chunk: usize) -> Option<MessageBound> {
        recorded(limit, bytes, chunk).get()
    }

    /// As [`watched`], keeping the record's position.
    fn recorded(limit: usize, bytes: &[u8], chunk: usize) -> Overflow {
        let overflow = Overflow::default();
        let mut prefixes = Prefixes::new(limit, overflow.clone());
        for piece in bytes.chunks(chunk) {
            prefixes.read(piece);
        }
        overflow
    }

    #[test]
    fn messages_at_the_bound_are_not_recorded_however_the_bytes_are_split() {
        let bytes = [message(0, &[1; 4]), message(0, &[]), message(0, &[2; 4])].concat();
        for chunk in 1..=bytes.len() {
            assert_eq!(watched(4, &bytes, chunk), None, "chunk {chunk}");
        }
    }

    #[test]
    fn the_first_prefix_over_the_bound_is_recorded_however_the_bytes_are_split() {
        // A body byte that looks like a large prefix is skipped, not read as one.
        let bytes = [
            message(0, &[0xff; 4]),
            message(0, &[3; 5]),
            message(0, &[4; 9]),
        ]
        .concat();
        for chunk in 1..=bytes.len() {
            assert_eq!(
                watched(4, &bytes, chunk),
                Some(MessageBound { size: 5, limit: 4 }),
                "chunk {chunk}"
            );
        }
    }

    #[test]
    fn a_prefix_is_recorded_before_its_body_arrives() {
        let prefix = &message(0, &[0; 9])[..PREFIX];
        assert_eq!(
            watched(4, prefix, PREFIX),
            Some(MessageBound { size: 9, limit: 4 })
        );
        assert_eq!(watched(4, &prefix[..PREFIX - 1], PREFIX), None);
    }

    #[test]
    fn a_nonzero_flag_ends_the_watch_without_a_record() {
        for flag in [1, 2, 0xff] {
            let bytes = [message(flag, &[0; 2]), message(0, &[0; 9])].concat();
            assert_eq!(watched(4, &bytes, bytes.len()), None, "flag {flag}");
        }
    }

    #[test]
    fn check_compares_as_tonic_does() {
        assert_eq!(check(4, 4), Ok(()));
        assert_eq!(check(5, 4), Err(MessageBound { size: 5, limit: 4 }));
        assert_eq!(check(0, 0), Ok(()));
    }

    #[test]
    fn the_record_is_the_cause_only_at_its_position_however_the_bytes_are_split() {
        // An empty message is a whole message too.
        let bytes = [message(0, &[1; 4]), message(0, &[]), message(0, &[2; 9])].concat();
        let over = MessageBound { size: 9, limit: 4 };
        for chunk in 1..=bytes.len() {
            let overflow = recorded(4, &bytes, chunk);
            assert_eq!(overflow.get(), Some(over), "chunk {chunk}");
            assert_eq!(overflow.cause(2), Some(over), "chunk {chunk}");
            for yielded in [0, 1, 3] {
                assert_eq!(
                    overflow.cause(yielded),
                    None,
                    "chunk {chunk}, yielded {yielded}"
                );
            }
        }
        assert_eq!(recorded(4, &message(0, &[0; 9]), 1).cause(0), Some(over));
        assert_eq!(Overflow::default().cause(0), None);
    }

    #[test]
    fn a_position_past_the_counter_is_never_recorded() {
        let over = MessageBound { size: 9, limit: 4 };
        // Control: the last position the counter holds is still recorded exactly.
        let overflow = Overflow::default();
        let mut prefixes = Prefixes::new(4, overflow.clone());
        prefixes.accepted = usize::MAX;
        prefixes.read(&message(0, &[0; 9]));
        assert_eq!(overflow.cause(usize::MAX), Some(over));

        // One more in-bound message cannot be counted: the watch stops, so a later
        // prefix over the bound is not recorded at a wrapped or saturated position.
        let overflow = Overflow::default();
        let mut prefixes = Prefixes::new(4, overflow.clone());
        prefixes.accepted = usize::MAX;
        prefixes.read(&[message(0, &[1; 4]), message(0, &[0; 9])].concat());
        assert_eq!(overflow.get(), None);
        assert_eq!(prefixes.accepted, usize::MAX);
    }

    // A counterexample and its control, through tonic's real `Streaming`
    // over `WatchedBody`: one DATA frame holding a 1-byte message `0xff`, then only the
    // prefix of a 64-byte message, under a bound of 32.

    const LIMIT: usize = 32;
    const OVER: MessageBound = MessageBound {
        size: 64,
        limit: LIMIT,
    };

    /// A response body yielding the given data frames in order, then its end.
    struct Frames(VecDeque<Bytes>);

    impl Body for Frames {
        type Data = Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
            Poll::Ready(
                self.get_mut()
                    .0
                    .pop_front()
                    .map(|data| Ok(Frame::data(data))),
            )
        }
    }

    /// As the call path's decoder: wire bytes out, never an error.
    struct Identity;

    impl Decoder for Identity {
        type Item = Bytes;
        type Error = Status;

        fn decode(&mut self, src: &mut DecodeBuf<'_>) -> Result<Option<Bytes>, Status> {
            Ok(Some(src.copy_to_bytes(src.remaining())))
        }
    }

    fn one_frame() -> Bytes {
        let mut frame = message(0, &[0xff]);
        frame.extend_from_slice(&[0, 0, 0, 0, 64]);
        Bytes::from(frame)
    }

    fn streaming<T, D>(decoder: D) -> (Streaming<T>, Overflow)
    where
        D: Decoder<Item = T, Error = Status> + Send + 'static,
    {
        let overflow = Overflow::default();
        let body = WatchedBody {
            body: Box::pin(Frames(VecDeque::from([one_frame()]))),
            prefixes: Prefixes::new(LIMIT, overflow.clone()),
        };
        let streaming =
            Streaming::new_response(decoder, body, http::StatusCode::OK, None, Some(LIMIT));
        (streaming, overflow)
    }

    /// The counterexample, with reflection's decoder: the earlier answer fails to decode
    /// while the record already exists, so the status is not the bound's.
    #[tokio::test]
    async fn an_earlier_answers_decode_failure_is_not_the_bounds_refusal() {
        let decoder =
            tonic_prost::ProstCodec::<ServerReflectionResponse, ServerReflectionResponse>::default(
            )
            .decoder();
        let (mut answers, overflow) = streaming(decoder);
        let status = answers
            .message()
            .await
            .expect_err("the first answer does not decode");
        assert_ne!(
            status.code(),
            Code::OutOfRange,
            "not tonic's limit refusal: {status:?}"
        );
        assert_eq!(
            overflow.get(),
            Some(OVER),
            "recorded with the frame, before the failure"
        );
        assert_eq!(overflow.cause(0), None, "the earlier answer's own failure");
    }

    /// The control: every earlier message is yielded, and the next status is tonic's
    /// refusal of the recorded prefix.
    #[tokio::test]
    async fn the_refusal_after_every_earlier_message_is_the_bounds() {
        let (mut messages, overflow) = streaming(Identity);
        let first = messages.message().await.expect("the earlier message");
        assert_eq!(first.as_deref(), Some(&[0xff][..]));
        let status = messages
            .message()
            .await
            .expect_err("tonic's own limit refusal");
        assert_eq!(status.code(), Code::OutOfRange, "{status:?}");
        assert_eq!(overflow.cause(1), Some(OVER));
    }
}
