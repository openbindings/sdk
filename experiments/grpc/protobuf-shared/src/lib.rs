//! Isolated trial: what gRPC, gRPC-Web and Connect can share when each carries
//! protobuf binary. [`correspond`] is the whole shared part. [`framing`] holds the
//! synthetic per-protocol controls and never sees a descriptor or a message.
#![forbid(unsafe_code)]

pub mod framing;

use std::fmt;

use prost::{DecodeError, Message};
use prost_reflect::{DescriptorPool, DynamicMessage, MethodDescriptor, Value};

/// Which of the method's two message types applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Request,
    Response,
}

/// The value to map: a native one on its way out, or one message's binary on its way in.
pub enum Carried<'a, T> {
    Native(&'a T),
    Binary(&'a [u8]),
}

/// One value under the method's descriptor, in each form a caller may need.
#[derive(Debug)]
pub struct Corresponded<T> {
    /// The resolved method. Its streaming flags are for the protocol to act on.
    pub method: MethodDescriptor,
    /// The value under the borrowed descriptor. This is the complete form.
    pub message: DynamicMessage,
    /// `message` in protobuf binary: what any of the three framings carries.
    pub payload: Vec<u8>,
    /// `payload` as the native type. A field the type does not declare is absent here.
    pub native: T,
    /// Fields the descriptor does not declare. Reported, not judged: whether a binary
    /// response carrying one is refused is an open decision.
    pub undeclared: Vec<Undeclared>,
}

/// An undeclared field's number and the dotted field path of the message holding it,
/// empty for the root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Undeclared {
    pub within: String,
    pub number: u32,
}

#[derive(Debug)]
pub enum CorrespondError {
    /// Not `<fully-qualified-service>/<method>`.
    Selector(String),
    /// Well formed, but no declared method matches byte-exactly.
    UnknownSelector(String),
    /// The value is not the descriptor's message type in protobuf binary.
    Message(DecodeError),
    /// The descriptor's message does not decode as the native type.
    Native(DecodeError),
}

impl fmt::Display for CorrespondError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Selector(selector) => {
                write!(f, "{selector:?} is not <fully-qualified-service>/<method>")
            }
            Self::UnknownSelector(selector) => write!(f, "no declared method is {selector:?}"),
            Self::Message(error) => write!(f, "not the method's message type: {error}"),
            Self::Native(error) => write!(f, "not the native type: {error}"),
        }
    }
}

impl std::error::Error for CorrespondError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Message(error) | Self::Native(error) => Some(error),
            Self::Selector(_) | Self::UnknownSelector(_) => None,
        }
    }
}

/// Resolve `selector` in the borrowed pool and map one value through protobuf binary.
///
/// The pool's owner has already built and range-checked it, as the adapter's
/// `descriptor.rs` does; neither check is repeated here. No JSON is involved.
pub fn correspond<T: Message + Default>(
    pool: &DescriptorPool,
    selector: &str,
    side: Side,
    carried: Carried<'_, T>,
) -> Result<Corresponded<T>, CorrespondError> {
    let (service, method) = selector
        .split_once('/')
        .filter(|(service, method)| {
            !service.is_empty() && !method.is_empty() && !method.contains('/')
        })
        .ok_or_else(|| CorrespondError::Selector(selector.to_owned()))?;
    // Byte-exact, as in the adapter: no lookup that might normalize a leading dot.
    let method = pool
        .services()
        .find(|candidate| candidate.full_name() == service)
        .and_then(|service| {
            service
                .methods()
                .find(|candidate| candidate.name() == method)
        })
        .ok_or_else(|| CorrespondError::UnknownSelector(selector.to_owned()))?;
    let desc = match side {
        Side::Request => method.input(),
        Side::Response => method.output(),
    };

    let encoded;
    let binary: &[u8] = match carried {
        Carried::Native(native) => {
            encoded = native.encode_to_vec();
            &encoded
        }
        Carried::Binary(binary) => binary,
    };
    let message = DynamicMessage::decode(desc, binary).map_err(CorrespondError::Message)?;
    let payload = message.encode_to_vec();
    let native = T::decode(payload.as_slice()).map_err(CorrespondError::Native)?;
    let mut undeclared = Vec::new();
    collect_undeclared(&message, "", &mut undeclared);
    Ok(Corresponded {
        method,
        message,
        payload,
        native,
        undeclared,
    })
}

/// Recursion is bounded by the decoder's own nesting limit.
fn collect_undeclared(message: &DynamicMessage, within: &str, found: &mut Vec<Undeclared>) {
    found.extend(message.unknown_fields().map(|field| Undeclared {
        within: within.to_owned(),
        number: field.number(),
    }));
    let fields = message
        .fields()
        .map(|(field, value)| (field.name().to_owned(), value));
    let extensions = message
        .extensions()
        .map(|(extension, value)| (format!("[{}]", extension.full_name()), value));
    for (name, value) in fields.chain(extensions) {
        let path = if within.is_empty() {
            name
        } else {
            format!("{within}.{name}")
        };
        let mut nested = |value: &Value| {
            if let Value::Message(message) = value {
                collect_undeclared(message, &path, found);
            }
        };
        match value {
            Value::List(values) => values.iter().for_each(nested),
            Value::Map(entries) => entries.values().for_each(nested),
            value => nested(value),
        }
    }
}
