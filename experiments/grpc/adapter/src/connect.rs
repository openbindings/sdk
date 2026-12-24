//! One connection to the destination the transport decision fixed: name lookup or the host's
//! own answer, TCP,
//! TLS where it was decided, then HTTP/2. Built here, on hyper and rustls, rather than
//! through tonic's channel, for three reasons: nothing is dialed twice behind the
//! adapter's back, a failure to connect keeps its cause, and the connection ends with
//! the RPC that owns it.
use std::{
    fmt,
    future::Future,
    io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, ready},
    time::Duration,
};

use http_body::Frame;
use hyper::client::conn::http2;
use hyper_util::rt::TokioIo;
use prost::bytes::Bytes;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpStream, lookup_host},
    sync::watch,
    task::JoinSet,
};
use tokio_rustls::{
    TlsConnector,
    rustls::{self, CertificateError},
};
use tonic::{
    Status,
    body::Body,
    codegen::{
        Service,
        http::{HeaderValue, Request, Response, Uri, header::USER_AGENT},
    },
};

use crate::{
    address::{Destination, Host},
    error::ConnectFailure,
    host::Addresses,
    tls::{H2, Tls},
};

/// gRPC's form for a client library: `grpc-<language>-<variant>/<version>`.
const AGENT: &str = concat!("grpc-rust-openbindings/", env!("CARGO_PKG_VERSION"));

/// How long one address of a name is tried alone before the next joins it (RFC 8305).
const NEXT_ADDRESS: Duration = Duration::from_millis(250);

/// How long the tasks of an ended RPC may still take to hand the peer its reset and
/// close. A peer that stops reading cannot hold the socket beyond this.
const LINGER: Duration = Duration::from_secs(1);

/// The most metadata taken in one block of headers or trailers, as HTTP/2 counts it: each
/// name and value, and 32 bytes for each pair. The server is told. It is hyper's own default,
/// and this side's limit, not gRPC's.
const MAX_METADATA: u32 = 16 * 1024;

/// What the transport decision fixed: one recipient, and TLS or plaintext. Nothing after
/// it chooses again, so a TLS failure can never become a plaintext attempt.
#[derive(Clone)]
pub(crate) struct Dial {
    pub(crate) to: Destination,
    /// The host's own answer to where that is, in place of a lookup.
    pub(crate) addresses: Option<Addresses>,
    pub(crate) tls: Option<Tls>,
}

impl fmt::Debug for Dial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dial")
            .field("to", &self.to)
            .field("tls", &self.tls.as_ref().map(|tls| &tls.name))
            .finish()
    }
}

impl Dial {
    /// The scheme and `:authority` of every request: the destination as `host:port`,
    /// whatever name the certificate is verified against.
    pub(crate) fn origin(&self) -> Uri {
        let scheme = if self.tls.is_some() { "https" } else { "http" };
        format!("{scheme}://{}", self.to)
            .parse()
            .expect("a dial address is a valid authority")
    }

    /// Connect. No RPC has been sent when this fails. The future owns every socket it
    /// opens, an unfinished TLS handshake included, so dropping it closes them.
    pub(crate) async fn connect(&self) -> Result<Connection, ConnectFailure> {
        let tcp = reach(self.addresses().await?).await?;
        match &self.tls {
            None => handshake(tcp).await,
            Some(tls) => {
                let stream = TlsConnector::from(tls.config.clone())
                    .connect(tls.name.clone(), tcp)
                    .await
                    .map_err(|error| tls_failure(&error))?;
                if stream.get_ref().1.alpn_protocol() != Some(H2) {
                    return Err(ConnectFailure::Http2NotSelected);
                }
                handshake(stream).await
            }
        }
    }

    async fn addresses(&self) -> Result<Vec<SocketAddr>, ConnectFailure> {
        if let Some(address_of) = &self.addresses {
            let address = address_of(&self.to).ok_or(ConnectFailure::NameLookup)?;
            return Ok(vec![address]);
        }
        match self.to.host() {
            Host::Ip(ip) => Ok(vec![SocketAddr::new(*ip, self.to.port())]),
            // This computer, by definition (RFC 6761, 6.3). Nobody is asked: a hosts file or a
            // name server could say otherwise, and a host that allows only this computer
            // allows the name. A certificate is still verified for the name.
            Host::Dns(name) if name.eq_ignore_ascii_case("localhost") => {
                let addresses = [Ipv6Addr::LOCALHOST.into(), Ipv4Addr::LOCALHOST.into()];
                Ok(addresses
                    .map(|ip| SocketAddr::new(ip, self.to.port()))
                    .into())
            }
            Host::Dns(name) => lookup_host((name.as_str(), self.to.port()))
                .await
                .map(Iterator::collect)
                .map_err(|_| ConnectFailure::NameLookup),
        }
    }
}

/// The first address to accept, tried in the order the lookup gave. The next address
/// joins when the ones before it have failed or taken [`NEXT_ADDRESS`].
async fn reach(addresses: Vec<SocketAddr>) -> Result<TcpStream, ConnectFailure> {
    let mut waiting = addresses.into_iter();
    // Dropped with this future, which ends every attempt still running.
    let mut attempts = JoinSet::new();
    loop {
        if let Some(address) = waiting.next() {
            attempts.spawn(TcpStream::connect(address));
        }
        tokio::select! {
            ended = attempts.join_next() => match ended {
                Some(Ok(Ok(stream))) => {
                    // Small messages leave at once. Failing to set it changes no outcome.
                    let _ = stream.set_nodelay(true);
                    return Ok(stream);
                }
                None => return Err(ConnectFailure::Unreachable),
                Some(_) => {}
            },
            () = tokio::time::sleep(NEXT_ADDRESS), if waiting.len() > 0 => {}
        }
    }
}

fn tls_failure(error: &io::Error) -> ConnectFailure {
    let cause = error
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<rustls::Error>());
    match cause {
        Some(rustls::Error::InvalidCertificate(
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
        )) => ConnectFailure::CertificateName,
        Some(rustls::Error::InvalidCertificate(_)) => ConnectFailure::Certificate,
        _ => ConnectFailure::Tls,
    }
}

async fn handshake<S>(stream: S) -> Result<Connection, ConnectFailure>
where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let (open, released) = watch::channel(());
    let tasks = Tasks(released);
    let (requests, connection) = http2::Builder::new(tasks.clone())
        .max_header_list_size(MAX_METADATA)
        .handshake(TokioIo::new(stream))
        .await
        .map_err(|_| ConnectFailure::Closed)?;
    hyper::rt::Executor::execute(&tasks, async move {
        // Its error also reaches the RPC, which reports it.
        let _ = connection.await;
    });
    Ok(Connection {
        requests: Requests(requests),
        _open: open,
    })
}

/// An open connection. It belongs to one RPC, or to one reflection resolution. Dropping
/// it ends the connection, at the latest [`LINGER`] later.
pub(crate) struct Connection {
    requests: Requests,
    _open: watch::Sender<()>,
}

impl Connection {
    pub(crate) fn requests(&self) -> Requests {
        self.requests.clone()
    }
}

/// Runs the connection's tasks, and ends those that outlive their [`Connection`].
#[derive(Clone)]
struct Tasks(watch::Receiver<()>);

impl<F> hyper::rt::Executor<F> for Tasks
where
    F: Future<Output = ()> + Send + 'static,
{
    fn execute(&self, task: F) {
        let mut open = self.0.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = task => {}
                () = async {
                    // Nothing is ever sent: this ends when the connection is dropped.
                    while open.changed().await.is_ok() {}
                    tokio::time::sleep(LINGER).await;
                } => {}
            }
        });
    }
}

/// The connection as the service tonic's gRPC client sends its requests to.
#[derive(Clone)]
pub(crate) struct Requests(http2::SendRequest<Sent>);

impl Service<Request<Body>> for Requests {
    type Response = Response<hyper::body::Incoming>;
    type Error = hyper::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, hyper::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), hyper::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, mut request: Request<Body>) -> Self::Future {
        let headers = request.headers_mut();
        headers.insert(USER_AGENT, HeaderValue::from_static(AGENT));
        Box::pin(self.0.send_request(request.map(Sent)))
    }
}

/// A request body. It fails only when this side gives the call up. hyper then resets the
/// stream with the HTTP/2 code it finds among the error's causes, or else INTERNAL_ERROR.
/// gRPC's code for it is CANCEL, and tonic drops the cause an encoder gives.
struct Sent(Body);

impl http_body::Body for Sent {
    type Data = Bytes;
    type Error = Status;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Status>>> {
        let frame = ready!(Pin::new(&mut self.0).poll_frame(cx));
        Poll::Ready(frame.map(|frame| {
            frame.map_err(|mut status| {
                status.set_source(Arc::new(h2::Error::from(h2::Reason::CANCEL)));
                status
            })
        }))
    }

    fn is_end_stream(&self) -> bool {
        self.0.is_end_stream()
    }
}

#[cfg(test)]
mod tests {
    use std::{future::poll_fn, pin::pin};

    use super::*;
    use crate::address::{DialAddress, Scheme};

    /// Whoever allows only this computer allows `localhost`, so nobody else is asked where it
    /// is: a hosts file or a name server can say what it likes (RFC 6761, 6.3).
    #[tokio::test]
    async fn localhost_is_this_computer_and_is_not_looked_up() {
        for name in ["localhost", "LocalHost"] {
            let location = DialAddress::parse(&format!("grpc://{name}:50051")).expect("a location");
            assert_eq!(location.scheme(), Some(Scheme::Plaintext));
            let dial = Dial {
                to: location.destination().clone(),
                addresses: None,
                tls: None,
            };
            let mut addresses = pin!(dial.addresses());
            // A lookup is never there at once.
            let first = poll_fn(|cx| Poll::Ready(addresses.as_mut().poll(cx))).await;
            let Poll::Ready(Ok(addresses)) = first else {
                panic!("{name} is looked up");
            };
            assert_eq!(addresses.len(), 2);
            for address in addresses {
                assert!(address.ip().is_loopback() && address.port() == 50051);
            }
        }
    }
}
