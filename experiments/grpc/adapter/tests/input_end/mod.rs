//! How a caller ended its input, as HTTP/2 had it.
//!
//! tonic's server takes a stream reset with CANCEL, gRPC's code for a call given up, for a
//! finished input. A service in [`Telling`] gets it as an error instead, as it gets every
//! other reset, and [`reset`] has the code.
use std::{
    error::Error,
    task::{Context, Poll},
};

use h2::Reason;
use tonic::{
    Code, Status,
    body::Body,
    codegen::{Body as HttpBody, Bytes, Pin, Service, http::Request},
    server::NamedService,
};

#[derive(Clone)]
pub struct Telling<S>(pub S);

impl<S: NamedService> NamedService for Telling<S> {
    const NAME: &'static str = S::NAME;
}

impl<S: Service<Request<Body>>> Service<Request<Body>> for Telling<S> {
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.0.poll_ready(cx)
    }
    fn call(&mut self, request: Request<Body>) -> S::Future {
        self.0.call(request.map(|body| Body::new(Told(body))))
    }
}

struct Told(Body);

impl HttpBody for Told {
    type Data = Bytes;
    type Error = Status;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, Status>>> {
        let frame = Pin::new(&mut self.0).poll_frame(cx);
        frame.map_err(|status| {
            let mut told = Status::new(Code::Aborted, status.to_string());
            told.set_source(std::sync::Arc::new(status));
            told
        })
    }
    fn is_end_stream(&self) -> bool {
        self.0.is_end_stream()
    }
}

/// The code of the reset by which the caller ended its input, if it was one.
pub fn reset(status: &Status) -> Option<Reason> {
    let mut cause = status.source();
    while let Some(error) = cause {
        if let Some(error) = error.downcast_ref::<h2::Error>() {
            return error
                .reason()
                .filter(|_| error.is_reset() && error.is_remote());
        }
        cause = error.source();
    }
    None
}
