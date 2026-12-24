//! What a message needs that its method's own files do not declare (GRPC-P-17). An `Any`
//! names a type and an extension belongs to a file that the bound service seldom imports,
//! so with a reflected schema the server is asked for them, once each for a binding. With
//! supplied `content` nothing is ever asked.
//!
//! [`needed_by_input`] and [`needed_by_response`] only find what is missing. They judge
//! nothing: whatever stays missing after the server was asked is for `protojson.rs` to
//! refuse or leave out, exactly as with a supplied schema.
use std::{
    collections::BTreeSet,
    fmt,
    sync::{Arc, Mutex, PoisonError},
};

use openbindings::{JsonRef, JsonValue};
use prost::bytes::Bytes;
use prost_reflect::{
    DescriptorPool, DynamicMessage, Kind, MessageDescriptor, ReflectMessage as _, Value,
};
use tokio::time::{Instant, timeout_at};

use crate::{
    error::{ReflectionFailure, ResolveError},
    named::Root,
    reflect::{Access, Ask, Closure, MAX_FILES, Session, Stopped, Work},
    wire,
};

const ANY: &str = "google.protobuf.Any";
/// Their objects hold the caller's own names, never fields.
const OPEN_OBJECTS: [&str; 3] = [
    "google.protobuf.Struct",
    "google.protobuf.Value",
    "google.protobuf.ListValue",
];

/// One declaration the schema does not have.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Need {
    /// A message type or an extension, by its full name.
    Symbol(String),
    /// The extension of `message` with this number.
    Extension { message: String, number: u32 },
}

/// The schema one binding was reflected from, and the authorized way to ask its server for
/// more of it. Clones share both.
#[derive(Clone)]
pub(crate) struct Lookup(Arc<Inner>);

struct Inner {
    access: Access,
    held: Mutex<Arc<Held>>,
    /// Taken while asking, so that calls of one binding do not ask the same twice.
    asking: tokio::sync::Mutex<()>,
}

struct Held {
    closure: Closure,
    pool: DescriptorPool,
    /// Asked for already, whatever the answer was.
    asked: BTreeSet<Need>,
}

// The access holds metadata, which can be credentials.
impl fmt::Debug for Lookup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lookup").finish_non_exhaustive()
    }
}

impl Lookup {
    pub(crate) async fn new(
        access: Access,
        closure: Closure,
        deadline: Instant,
    ) -> Result<Self, ResolveError> {
        let (closure, pool) = closure.built(deadline).await?;
        let held = Held {
            pool,
            closure,
            asked: BTreeSet::new(),
        };
        Ok(Self(Arc::new(Inner {
            access,
            held: Mutex::new(Arc::new(held)),
            asking: tokio::sync::Mutex::new(()),
        })))
    }

    /// The schema as it is now.
    pub(crate) fn pool(&self) -> DescriptorPool {
        self.held().pool.clone()
    }

    fn held(&self) -> Arc<Held> {
        (self.0.held.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// `message` in the schema as it is now, if `needs` finds nothing there that the
    /// server has not been asked for. Never waits.
    pub(crate) fn ready(
        &self,
        message: &MessageDescriptor,
        needs: impl Fn(&MessageDescriptor) -> BTreeSet<Need>,
    ) -> Option<MessageDescriptor> {
        let held = self.held();
        let message = held.pool.get_message_by_name(message.full_name())?;
        needs(&message).is_subset(&held.asked).then_some(message)
    }

    /// As [`Self::ready`], after asking the server for whatever `needs` finds, and again
    /// for what the answers need in turn.
    pub(crate) async fn complete(
        &self,
        message: &MessageDescriptor,
        deadline: Instant,
        needs: impl Fn(&MessageDescriptor) -> BTreeSet<Need>,
    ) -> Result<MessageDescriptor, ResolveError> {
        if let Some(message) = self.ready(message, &needs) {
            return Ok(message);
        }
        let _asking = timeout_at(deadline, self.0.asking.lock())
            .await
            .map_err(|_| ReflectionFailure::DeadlineElapsed)?;
        loop {
            let held = self.held();
            let current = (held.pool.get_message_by_name(message.full_name()))
                .ok_or_else(|| ResolveError::Descriptor("the bound message is gone".into()))?;
            let missing: Vec<_> = needs(&current).difference(&held.asked).cloned().collect();
            if missing.is_empty() {
                return Ok(current);
            }
            if held.asked.len() + missing.len() > MAX_FILES {
                return Err(ReflectionFailure::ClosureBound { limit: MAX_FILES }.into());
            }
            let more = More {
                closure: &held.closure,
                needs: &missing,
            };
            let closure = self.0.access.run(&more, deadline).await?;
            let (closure, pool) = closure.built(deadline).await?;
            let mut asked = held.asked.clone();
            asked.extend(missing);
            let held = Held {
                pool,
                closure,
                asked,
            };
            *(self.0.held.lock()).unwrap_or_else(PoisonError::into_inner) = Arc::new(held);
        }
    }
}

/// The files that declare `needs`, with their imports, added to `closure`.
struct More<'a> {
    closure: &'a Closure,
    needs: &'a [Need],
}

impl Work for More<'_> {
    type Found = Closure;

    async fn run(&self, session: &mut Session<'_>) -> Result<Closure, Stopped> {
        let mut closure = self.closure.clone();
        for need in self.needs {
            let ask = match need.clone() {
                Need::Symbol(name) => Ask::Symbol(name),
                Need::Extension { message, number } => Ask::Extension { message, number },
            };
            // That the server has none settles the matter (GRPC-P-17).
            closure.fetch(session, ask).await?;
        }
        let needs: Vec<_> = (self.needs.iter().cloned())
            .map(|need| match need {
                Need::Symbol(name) => Root::Symbol(name),
                Need::Extension { message, number } => Root::Extension { message, number },
            })
            .collect();
        closure.complete(session, &needs).await?;
        Ok(closure)
    }
}

/// Whether any message under `root` can need more than its schema declares. If not, no
/// message has to be searched.
pub(crate) fn possible(root: &MessageDescriptor) -> bool {
    let mut seen = BTreeSet::new();
    let mut pending = vec![root.clone()];
    while let Some(message) = pending.pop() {
        if message.full_name() == ANY || message.extension_ranges().len() > 0 {
            return true;
        }
        if seen.insert(message.full_name().to_owned()) {
            pending.extend(message.fields().filter_map(|field| match field.kind() {
                Kind::Message(message) => Some(message),
                _ => None,
            }));
        }
    }
    false
}

/// How the messages of one field stand in JSON.
enum Slot {
    One(MessageDescriptor),
    List(MessageDescriptor),
    Map(MessageDescriptor),
}

fn slot(kind: Kind, list: bool, map: bool) -> Option<Slot> {
    let Kind::Message(message) = kind else {
        return None;
    };
    if !map {
        return Some(if list {
            Slot::List(message)
        } else {
            Slot::One(message)
        });
    }
    match message.map_entry_value_field().kind() {
        Kind::Message(value) => Some(Slot::Map(value)),
        _ => None,
    }
}

/// The type an `Any`'s URL names: what follows its last `/`.
fn type_name(url: &str) -> Option<&str> {
    (url.rsplit_once('/')).and_then(|(_, name)| (!name.is_empty()).then_some(name))
}

/// What `value`, an input for `root`, names that the schema `root` belongs to lacks.
pub(crate) fn needed_by_input(root: &MessageDescriptor, value: &JsonValue) -> BTreeSet<Need> {
    let mut needs = BTreeSet::new();
    // Iterative: a caller chooses how deep the value is.
    let mut pending = vec![(Slot::One(root.clone()), value.view())];
    while let Some((slot, value)) = pending.pop() {
        match slot {
            Slot::One(message) => object(message, value, &mut pending, &mut needs),
            Slot::List(message) => pending.extend(
                (value.elements().into_iter().flatten())
                    .map(|element| (Slot::One(message.clone()), element)),
            ),
            Slot::Map(message) => pending.extend(
                (value.members().into_iter().flatten())
                    .map(|member| (Slot::One(message.clone()), member.value)),
            ),
        }
    }
    needs
}

fn object<'v>(
    mut message: MessageDescriptor,
    value: JsonRef<'v>,
    pending: &mut Vec<(Slot, JsonRef<'v>)>,
    needs: &mut BTreeSet<Need>,
) {
    let member = |wanted: &str| {
        (value.members().into_iter().flatten())
            .find(|member| member.name.as_str().as_deref() == Some(wanted))
            .map(|member| member.value)
    };
    if message.full_name() == ANY {
        let url = member("@type").and_then(|url| url.as_str());
        let Some(name) = url.as_deref().and_then(type_name) else {
            return;
        };
        match message.parent_pool().get_message_by_name(name) {
            None => {
                needs.insert(Need::Symbol(name.to_owned()));
                return;
            }
            Some(payload) if payload.full_name() == ANY => {
                pending.extend(member("value").map(|value| (Slot::One(payload), value)));
                return;
            }
            // Its members stand beside `@type`.
            Some(payload) => message = payload,
        }
    }
    if OPEN_OBJECTS.contains(&message.full_name()) {
        return;
    }
    for member in value.members().into_iter().flatten() {
        let Some(name) = member.name.as_str() else {
            continue;
        };
        let field =
            (message.get_field_by_json_name(&name)).or_else(|| message.get_field_by_name(&name));
        let slot = if let Some(field) = field {
            slot(field.kind(), field.is_list(), field.is_map())
        } else if let Some(name) = (name.strip_prefix('[')).and_then(|name| name.strip_suffix(']'))
        {
            match message.get_extension_by_full_name(name) {
                Some(field) => slot(field.kind(), field.is_list(), field.is_map()),
                None => {
                    if message.extension_ranges().len() > 0 {
                        needs.insert(Need::Symbol(name.to_owned()));
                    }
                    None
                }
            }
        } else {
            None
        };
        pending.extend(slot.map(|slot| (slot, member.value)));
    }
}

/// What the response `wire` names that the schema `root` belongs to lacks. Bytes that do
/// not decode need nothing here: they are refused where they are read.
pub(crate) fn needed_by_response(root: &MessageDescriptor, wire: &Bytes) -> BTreeSet<Need> {
    let mut needs = BTreeSet::new();
    // Each payload of an `Any` decodes by itself, so they wait here and not on the stack.
    let mut pending = vec![(root.clone(), wire.clone())];
    while let Some((message, wire)) = pending.pop() {
        if let Ok(message) = wire::decode(message, wire) {
            message_needs(&message, &mut pending, &mut needs);
        }
    }
    needs
}

/// The recursion is as deep as one message is, which decoding has bounded.
fn message_needs(
    message: &DynamicMessage,
    pending: &mut Vec<(MessageDescriptor, Bytes)>,
    needs: &mut BTreeSet<Need>,
) {
    let descriptor = message.descriptor();
    if descriptor.full_name() == ANY {
        let field = |number| message.get_field_by_number(number);
        let (Some(url), Some(payload)) = (field(1), field(2)) else {
            return;
        };
        if let (Some(url), Some(payload)) = (url.as_str(), payload.as_bytes())
            && let Some(name) = type_name(url)
        {
            match descriptor.parent_pool().get_message_by_name(name) {
                Some(kind) => pending.push((kind, payload.clone())),
                None => {
                    needs.insert(Need::Symbol(name.to_owned()));
                }
            }
        }
        return;
    }
    for field in message.unknown_fields() {
        let (number, _) = wire::number(field);
        if (descriptor.extension_ranges()).any(|range| range.contains(&number))
            // More than are ever asked for: no need to hold them all.
            && needs.len() <= MAX_FILES
        {
            needs.insert(Need::Extension {
                message: descriptor.full_name().to_owned(),
                number,
            });
        }
    }
    let values = (message.fields().map(|(_, value)| value))
        .chain(message.extensions().map(|(_, value)| value));
    for value in values {
        match value {
            Value::Message(message) => message_needs(message, pending, needs),
            Value::List(values) => {
                for message in values.iter().filter_map(Value::as_message) {
                    message_needs(message, pending, needs);
                }
            }
            Value::Map(values) => {
                for message in values.values().filter_map(Value::as_message) {
                    message_needs(message, pending, needs);
                }
            }
            _ => {}
        }
    }
}
