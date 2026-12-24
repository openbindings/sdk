//! What this side saw of one response, recorded before tonic reads it. tonic reports
//! every unsuccessful end as a `Status`: the server's own, its reading of a lost
//! connection or an HTTP error, and its refusal of a message. The code cannot say which
//! one it was, so it is not consulted. [`watch`] wraps the transport and records in
//! [`Observed`]:
//!
//! - the `grpc-status` the server sent, in its trailers or in headers that end the
//!   stream, with its message. Only this is ever reported as a status (GRPC-P-06, §9.4);
//! - how a response without one ended: a lost connection, a reset, an answer that is not
//!   gRPC, or a missing status;
//! - the first message this side does not read, because its prefix announces more than
//!   the grant's bound or marks it as compressed. No compression is ever offered.
//!
//! Body bytes pass unchanged and unbuffered. tonic reads the same bytes in the same order
//! and cannot get past the recorded prefix, but a frame can carry earlier messages with
//! it, and tonic decodes those first. So a record explains tonic's error only once every
//! earlier message has been yielded, which is why [`Observed::end`] takes their number.
//!
//! The status decides over a single response that cannot be read (GRPC-P-46), and tonic
//! gives up at such a message. So for a single response the watch takes out what tonic
//! could not read and lets it read on to the status. A message over the bound still stops
//! the RPC.
//!
//! Outgoing messages are measured with [`check`] before they are queued, by the same
//! comparison tonic's encoder applies afterwards, so a request over the bound is never
//! handed to the transport.
use std::{
    error::Error,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, ready},
};

use h2::Reason;
use http_body::{Body, Frame};
use prost::bytes::Bytes;
use tonic::{
    Code,
    codegen::{
        Service, StdError,
        http::{self, HeaderMap, HeaderValue, StatusCode, header::CONTENT_TYPE},
    },
};

use crate::error::{MessageBound, NoStatus, ServerText};

/// gRPC's message prefix: a compressed flag, then a big-endian `u32` length.
pub(crate) const PREFIX: usize = 5;

const STATUS: &str = "grpc-status";
const MESSAGE: &str = "grpc-message";

/// Response metadata removed before tonic parses it. tonic 0.14.11 panics on details that
/// are not base64, and replaces the server's code when the message is not UTF-8. It also
/// refuses any `grpc-encoding` it was not told to accept, even when no message is
/// compressed; the prefix says whether one is.
const UNREAD: [&str; 3] = ["grpc-status-details-bin", MESSAGE, "grpc-encoding"];

/// `size` against the bound, compared as tonic compares it: equal to the bound fits.
pub(crate) fn check(size: usize, limit: usize) -> Result<(), MessageBound> {
    if size > limit {
        Err(MessageBound { size, limit })
    } else {
        Ok(())
    }
}

/// How a response ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// The server's own `OK`, after whole messages only.
    Completed,
    /// The server's own status, other than `OK`, and its message.
    Status(Code, Option<ServerText>),
    /// The server sent no status.
    NoStatus(NoStatus),
    /// The next message is over the grant's bound. It was not read.
    Bound(MessageBound),
    /// The next message is compressed. It was not read.
    Compressed,
    /// The next message does not follow gRPC's framing, or does not decode.
    Malformed,
}

/// The record of one response.
#[derive(Clone, Default)]
pub(crate) struct Observed(Arc<Mutex<Seen>>);

#[derive(Default)]
struct Seen {
    unread: Option<Unread>,
    /// The first `grpc-status` the server sent, and the message beside it.
    status: Option<(Code, Option<ServerText>)>,
    /// Why there is none.
    missing: Option<NoStatus>,
    /// The body does not follow gRPC's framing, or ended inside a message.
    broken: bool,
}

/// The first message this side does not read.
#[derive(Clone, Copy)]
struct Unread {
    /// The bound it exceeds. `None` for a compressed message.
    bound: Option<MessageBound>,
    /// Whole messages before it.
    index: usize,
}

impl Observed {
    fn lock(&self) -> MutexGuard<'_, Seen> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How the response ended, once tonic yields no further message after `yielded`.
    pub(crate) fn end(&self, yielded: usize) -> End {
        let seen = self.lock();
        let unread = seen.unread.filter(|unread| unread.index == yielded);
        match (&seen.status, seen.missing, unread) {
            (Some((code, message)), _, _) if *code != Code::Ok => {
                End::Status(*code, message.clone())
            }
            (None, Some(missing), _) => End::NoStatus(missing),
            (_, _, Some(unread)) => unread.bound.map_or(End::Compressed, End::Bound),
            (Some(_), _, None) if !seen.broken => End::Completed,
            _ => End::Malformed,
        }
    }

    /// As [`Self::end`], when tonic reported an error, so the end is not a success.
    pub(crate) fn failure(&self, yielded: usize) -> End {
        match self.end(yielded) {
            End::Completed => End::Malformed,
            end => end,
        }
    }

    fn missing(&self, why: NoStatus) {
        self.lock().missing.get_or_insert(why);
    }

    /// Keep the server's status, and take out what tonic must not parse. Whether there
    /// was a status. One that is no number is none (GRPC-P-52), and tonic then sees none.
    ///
    /// Neither is one in headers that are not the `last` of the stream: gRPC has the status
    /// in the trailers, or in headers that are the whole answer (Trailers-Only).
    fn read(&self, headers: &mut HeaderMap, last: bool) -> bool {
        let code = (headers.remove(STATUS))
            .filter(|_| last)
            .and_then(|value| numbered(value.as_bytes()));
        if let Some(code) = code {
            let message = headers
                .get(MESSAGE)
                .and_then(|value| ServerText::from_wire(value.as_bytes()));
            self.lock().status.get_or_insert((code, message));
            headers.insert(STATUS, HeaderValue::from(code as i32));
        }
        for name in UNREAD {
            headers.remove(name);
        }
        code.is_some()
    }
}

/// The status a `grpc-status` value names: digits, read as a number (GRPC-P-06). One gRPC
/// does not define is `UNKNOWN`.
fn numbered(value: &[u8]) -> Option<Code> {
    if value.is_empty() || !value.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let number = std::str::from_utf8(value).ok()?.parse();
    Some(number.map_or(Code::Unknown, Code::from_i32))
}

/// What a transport error says about the server. Decided by type: tonic's and hyper's
/// texts are not consulted.
fn broken(error: &(dyn Error + 'static)) -> NoStatus {
    let mut source = Some(error);
    while let Some(error) = source {
        if let Some(error) = error.downcast_ref::<h2::Error>() {
            return match error.reason() {
                Some(reason) if error.is_reset() && error.is_remote() => NoStatus::Reset {
                    code: reason.into(),
                },
                Some(Reason::ENHANCE_YOUR_CALM) if error.is_library() => NoStatus::OwnLimit,
                _ if error.is_library() => NoStatus::Protocol,
                // A failed read or write, or the server closing the whole connection.
                _ => NoStatus::ConnectionLost,
            };
        }
        source = error.source();
    }
    NoStatus::ConnectionLost
}

/// `application/grpc`, alone or with a message format or parameters.
fn is_grpc(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.as_bytes().strip_prefix(b"application/grpc"))
        .is_some_and(|rest| matches!(rest.first(), None | Some(b'+' | b';')))
}

/// `inner` with its responses watched. Used for one RPC (or one reflection stream), so
/// the record belongs to that RPC. `single` if its method has a single response.
pub(crate) fn watch<S>(inner: S, limit: usize, single: bool) -> (Watched<S>, Observed) {
    let observed = Observed::default();
    let watched = Watched {
        inner,
        limit,
        single,
        observed: observed.clone(),
    };
    (watched, observed)
}

/// A transport whose responses are watched. Requests and readiness pass unchanged.
#[derive(Clone)]
pub(crate) struct Watched<S> {
    inner: S,
    limit: usize,
    single: bool,
    observed: Observed,
}

impl<S, Req, Res> Service<http::Request<Req>> for Watched<S>
where
    S: Service<http::Request<Req>, Response = http::Response<Res>>,
    S::Future: Send + 'static,
    S::Error: Into<StdError>,
    Res: Body + Send + 'static,
{
    type Response = http::Response<WatchedBody<Res>>;
    type Error = StdError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, StdError>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StdError>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, request: http::Request<Req>) -> Self::Future {
        let response = self.inner.call(request);
        let (limit, single, observed) = (self.limit, self.single, self.observed.clone());
        Box::pin(async move {
            let mut response = match response.await {
                Ok(response) => response,
                Err(error) => {
                    let error = error.into();
                    observed.missing(broken(&*error));
                    return Err(error);
                }
            };
            let status = response.status();
            let last = response.body().is_end_stream();
            let grpc = is_grpc(response.headers());
            let other = (status != StatusCode::OK || !grpc).then_some(NoStatus::NotGrpc {
                http_status: status.as_u16(),
            });
            if !observed.read(response.headers_mut(), last)
                && last
                && let Some(why) = other
            {
                observed.missing(why);
                return Err(why.into());
            }
            let mut prefixes = Prefixes::new(limit, single, observed);
            if !grpc {
                prefixes.no_messages();
            }
            Ok(response.map(|body| WatchedBody {
                body: Box::pin(body),
                prefixes,
                other,
            }))
        })
    }
}

/// A response body whose message prefixes and trailers are read as they pass.
pub(crate) struct WatchedBody<B> {
    body: Pin<Box<B>>,
    prefixes: Prefixes,
    /// Why there is no status if none follows, for an answer whose HTTP status or content
    /// type is not gRPC's. The status in its trailers counts all the same: for the HTTP status
    /// by GRPC-P-52, and for the content type because the kind leaves it open.
    other: Option<NoStatus>,
}

impl<B> WatchedBody<B> {
    /// The response ended without a status, for `why` if nothing before told.
    fn missing(&self, why: NoStatus) {
        self.prefixes.observed.missing(self.other.unwrap_or(why));
    }
}

impl<B> Body for WatchedBody<B>
where
    B: Body<Data = Bytes>,
    B::Error: Into<StdError>,
{
    type Data = Bytes;
    type Error = StdError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, StdError>>> {
        let this = self.get_mut();
        Poll::Ready(match ready!(this.body.as_mut().poll_frame(cx)) {
            Some(Ok(mut frame)) => {
                if let Some(data) = frame.data_mut() {
                    let passes = this.prefixes.read(data);
                    data.truncate(passes);
                    if this.prefixes.withheld && data.is_empty() {
                        // Between frames that nobody reads, the RPC's deadline is seen.
                        cx.waker().wake_by_ref();
                        return Poll::Pending;
                    }
                } else if let Some(trailers) = frame.trailers_mut() {
                    if !this.prefixes.observed.read(trailers, true) {
                        this.missing(NoStatus::Missing);
                    }
                    this.prefixes.ended();
                }
                Some(Ok(frame))
            }
            Some(Err(error)) => {
                let error = error.into();
                this.missing(broken(&*error));
                Some(Err(error))
            }
            None => {
                this.missing(NoStatus::Missing);
                this.prefixes.ended();
                None
            }
        })
    }

    // `is_end_stream` is not passed on: tonic never polls a body that is over from the
    // start, and that it ended without a status would go unrecorded.
}

/// Follows the message framing of the passing bytes, holding at most one prefix.
struct Prefixes {
    limit: usize,
    single: bool,
    observed: Observed,
    header: [u8; PREFIX],
    filled: usize,
    /// Body bytes of the current message still to pass.
    remaining: usize,
    /// Prefixes accepted within the bound: the position of the next message.
    accepted: usize,
    /// The framing is no longer followed: past a recorded message or an undefined flag,
    /// where tonic stops too. Also once `accepted` cannot count another message: nothing
    /// is recorded from then on, so no position is ever wrong.
    done: bool,
    /// What still arrives is kept from tonic: a single response, or an answer that is not
    /// gRPC, cannot be read.
    withheld: bool,
}

impl Prefixes {
    fn new(limit: usize, single: bool, observed: Observed) -> Self {
        Self {
            limit,
            single,
            observed,
            header: [0; PREFIX],
            filled: 0,
            remaining: 0,
            accepted: 0,
            done: false,
            withheld: false,
        }
    }

    /// The body holds no messages, whatever it is. It is read on for the status behind it.
    fn no_messages(&mut self) {
        self.done = true;
        self.withheld = true;
    }

    /// Follows `data` and returns how many of its bytes tonic may read.
    fn read(&mut self, data: &[u8]) -> usize {
        let whole = data.len();
        if self.withheld && whole > 0 {
            self.observed.lock().broken = true;
        }
        let mut data = data;
        // Where the message being read begins.
        let mut start = 0;
        while !self.done && !data.is_empty() {
            if self.remaining > 0 {
                let passed = self.remaining.min(data.len());
                self.remaining -= passed;
                data = &data[passed..];
                continue;
            }
            if self.filled == 0 {
                start = whole - data.len();
            }
            let taken = (PREFIX - self.filled).min(data.len());
            self.header[self.filled..self.filled + taken].copy_from_slice(&data[..taken]);
            self.filled += taken;
            data = &data[taken..];
            if self.filled < PREFIX {
                return whole;
            }
            self.filled = 0;
            let [flag, length @ ..] = self.header;
            let size = u32::from_be_bytes(length) as usize;
            match (flag, check(size, self.limit)) {
                (0, Ok(())) => match self.accepted.checked_add(1) {
                    Some(accepted) => {
                        self.accepted = accepted;
                        self.remaining = size;
                    }
                    None => self.done = true,
                },
                (0, Err(bound)) => self.unread(Some(bound)),
                (1, _) => {
                    self.unread(None);
                    self.withheld = self.single;
                }
                _ => {
                    self.observed.lock().broken = true;
                    self.done = true;
                    self.withheld = self.single;
                }
            }
        }
        if self.withheld { start } else { whole }
    }

    fn unread(&mut self, bound: Option<MessageBound>) {
        self.observed.lock().unread = Some(Unread {
            bound,
            index: self.accepted,
        });
        self.done = true;
    }

    /// The body is over. Bytes of an unfinished message make it a broken one.
    fn ended(&self) {
        if self.filled > 0 || self.remaining > 0 {
            self.observed.lock().broken = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::bytes::Buf as _;
    use std::collections::VecDeque;
    use tonic::{
        Status, Streaming,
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
        recorded(limit, bytes, chunk).unread()
    }

    /// As [`watched`], keeping the record's position.
    fn recorded(limit: usize, bytes: &[u8], chunk: usize) -> Observed {
        let observed = Observed::default();
        let mut prefixes = Prefixes::new(limit, false, observed.clone());
        for piece in bytes.chunks(chunk) {
            prefixes.read(piece);
        }
        observed
    }

    impl Observed {
        /// The bound recorded, whatever its position.
        fn unread(&self) -> Option<MessageBound> {
            self.lock().unread.and_then(|unread| unread.bound)
        }

        /// The bound, if it is what ended a response after `yielded` messages.
        fn cause(&self, yielded: usize) -> Option<MessageBound> {
            match self.failure(yielded) {
                End::Bound(bound) => Some(bound),
                _ => None,
            }
        }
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
    fn a_nonzero_flag_ends_the_watch_and_is_never_the_bounds() {
        for (flag, end) in [
            (1, End::Compressed),
            (2, End::Malformed),
            (0xff, End::Malformed),
        ] {
            let bytes = [
                message(0, &[0; 2]),
                message(flag, &[0; 9]),
                message(0, &[0; 9]),
            ]
            .concat();
            for chunk in 1..=bytes.len() {
                let observed = recorded(4, &bytes, chunk);
                assert_eq!(observed.unread(), None, "flag {flag}");
                assert_eq!(observed.failure(1), end, "flag {flag}");
                assert_eq!(observed.failure(0), End::Malformed, "flag {flag}");
            }
        }
    }

    #[test]
    fn a_status_counts_only_when_the_server_sent_it_after_whole_messages() {
        let seen = |status: Option<Code>, missing, broken| {
            let seen = Seen {
                unread: None,
                status: status.map(|code| (code, None)),
                missing,
                broken,
            };
            Observed(Arc::new(Mutex::new(seen)))
        };
        let (lost, aborted) = (NoStatus::ConnectionLost, Some(Code::Aborted));
        let sent = End::Status(Code::Aborted, None);
        for (observed, end) in [
            (seen(Some(Code::Ok), None, false), End::Completed),
            (seen(Some(Code::Ok), None, true), End::Malformed),
            (seen(aborted, None, true), sent.clone()),
            (seen(aborted, Some(lost), false), sent),
            (seen(None, Some(lost), false), End::NoStatus(lost)),
            (seen(None, None, false), End::Malformed),
        ] {
            assert_eq!(observed.end(0), end);
        }
        // An error from tonic is never a success, whatever status came with it.
        assert_eq!(seen(Some(Code::Ok), None, false).failure(0), End::Malformed);
    }

    #[test]
    fn only_grpc_content_types_are_grpc() {
        let typed = |value: &'static str| {
            HeaderMap::from_iter([(CONTENT_TYPE, http::HeaderValue::from_static(value))])
        };
        for value in [
            "application/grpc",
            "application/grpc+proto",
            "application/grpc;charset=utf-8",
        ] {
            assert!(is_grpc(&typed(value)), "{value}");
        }
        for value in ["text/html", "application/grpc-web", "application/json", ""] {
            assert!(!is_grpc(&typed(value)), "{value}");
        }
        assert!(!is_grpc(&HeaderMap::new()));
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
            let observed = recorded(4, &bytes, chunk);
            assert_eq!(observed.unread(), Some(over), "chunk {chunk}");
            assert_eq!(observed.cause(2), Some(over), "chunk {chunk}");
            for yielded in [0, 1, 3] {
                assert_eq!(
                    observed.cause(yielded),
                    None,
                    "chunk {chunk}, yielded {yielded}"
                );
            }
        }
        assert_eq!(recorded(4, &message(0, &[0; 9]), 1).cause(0), Some(over));
        assert_eq!(Observed::default().cause(0), None);
    }

    #[test]
    fn a_position_past_the_counter_is_never_recorded() {
        let over = MessageBound { size: 9, limit: 4 };
        // Control: the last position the counter holds is still recorded exactly.
        let observed = Observed::default();
        let mut prefixes = Prefixes::new(4, false, observed.clone());
        prefixes.accepted = usize::MAX;
        prefixes.read(&message(0, &[0; 9]));
        assert_eq!(observed.cause(usize::MAX), Some(over));

        // One more in-bound message cannot be counted: the watch stops, so a later
        // prefix over the bound is not recorded at a wrapped or saturated position.
        let observed = Observed::default();
        let mut prefixes = Prefixes::new(4, false, observed.clone());
        prefixes.accepted = usize::MAX;
        prefixes.read(&[message(0, &[1; 4]), message(0, &[0; 9])].concat());
        assert_eq!(observed.unread(), None);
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

    fn streaming<T, D>(decoder: D) -> (Streaming<T>, Observed)
    where
        D: Decoder<Item = T, Error = Status> + Send + 'static,
    {
        let observed = Observed::default();
        let body = WatchedBody {
            body: Box::pin(Frames(VecDeque::from([one_frame()]))),
            prefixes: Prefixes::new(LIMIT, false, observed.clone()),
            other: None,
        };
        let streaming =
            Streaming::new_response(decoder, body, http::StatusCode::OK, None, Some(LIMIT));
        (streaming, observed)
    }

    /// The counterexample, with reflection's decoder: the earlier answer fails to decode
    /// while the record already exists, so the status is not the bound's.
    #[tokio::test]
    async fn an_earlier_answers_decode_failure_is_not_the_bounds_refusal() {
        let decoder =
            tonic_prost::ProstCodec::<ServerReflectionResponse, ServerReflectionResponse>::default(
            )
            .decoder();
        let (mut answers, observed) = streaming(decoder);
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
            observed.unread(),
            Some(OVER),
            "recorded with the frame, before the failure"
        );
        assert_eq!(observed.cause(0), None, "the earlier answer's own failure");
    }

    /// The control: every earlier message is yielded, and the next status is tonic's
    /// refusal of the recorded prefix.
    #[tokio::test]
    async fn the_refusal_after_every_earlier_message_is_the_bounds() {
        let (mut messages, observed) = streaming(Identity);
        let first = messages.message().await.expect("the earlier message");
        assert_eq!(first.as_deref(), Some(&[0xff][..]));
        let status = messages
            .message()
            .await
            .expect_err("tonic's own limit refusal");
        assert_eq!(status.code(), Code::OutOfRange, "{status:?}");
        assert_eq!(observed.cause(1), Some(OVER));
    }
}
