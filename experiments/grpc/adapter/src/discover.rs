//! Discovery and drift maintenance over local descriptors, read with the resolver's
//! own machinery: [`descriptor::pool`] for content, [`descriptor::method`] for
//! byte-exact selection, [`descriptor::check_range`] for the accepted range and
//! [`Shape::of`] for the declared interaction.
//!
//! Only [`Catalog::reflect`] dials. Nothing here edits a document or changes a resolved binding. A report is a
//! diagnostic in the sense of the candidate's §6: the pin stays authoritative, and a
//! comparison never changes the bound method or its shape. Which selector a binding
//! names stays the author's choice; a report may list candidates and never picks one.
use std::collections::{BTreeSet, HashMap, HashSet};

use openbindings::JsonRef;
use prost_reflect::{
    Cardinality, DescriptorPool, EnumDescriptor, EnumValueDescriptor, ExtensionDescriptor,
    FieldDescriptor, Kind, MessageDescriptor, MethodDescriptor,
};

use tokio::time::Instant;

use crate::{
    address::DialAddress,
    descriptor::{self, Closures},
    editions,
    error::ResolveError,
    host::Grant,
    reflect::{Access, Listing},
    resolve::{GrpcBinding, Shape},
};

const ANY: &str = "google.protobuf.Any";

/// The well-known types whose ProtoJSON form is not the plain object of their fields.
/// The codec picks these forms by full name, so a structurally equal copy under
/// another name has another JSON form. `google.protobuf.Empty` is left out: its form,
/// `{}`, is the plain one.
const SPECIAL_FORMS: [&str; 17] = [
    ANY,
    "google.protobuf.Duration",
    "google.protobuf.Timestamp",
    "google.protobuf.FieldMask",
    "google.protobuf.Struct",
    "google.protobuf.Value",
    "google.protobuf.ListValue",
    "google.protobuf.NullValue",
    "google.protobuf.DoubleValue",
    "google.protobuf.FloatValue",
    "google.protobuf.Int64Value",
    "google.protobuf.UInt64Value",
    "google.protobuf.Int32Value",
    "google.protobuf.UInt32Value",
    "google.protobuf.BoolValue",
    "google.protobuf.StringValue",
    "google.protobuf.BytesValue",
];

/// The services and methods one descriptor pool declares.
#[derive(Clone, Debug)]
pub struct Catalog {
    pool: DescriptorPool,
}

/// One declared method, as a binding selecting it would resolve.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discovered {
    /// `<fully-qualified-service>/<method>`, exactly as `data.selector` names it.
    pub selector: String,
    /// The interaction shape the method descriptor declares.
    pub shape: Shape,
    /// The request message's full name.
    pub request: String,
    /// The response message's full name.
    pub response: String,
    /// `Err` is the refusal a binding to this method would get: its closure leaves
    /// the accepted schema range.
    pub range: Result<(), ResolveError>,
}

/// How a candidate catalog relates to what one pinned binding resolved to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drift {
    /// The binding's key in the document.
    pub key: String,
    /// The binding's selector, as authored (it matched byte-exactly).
    pub selector: String,
    /// What the candidate declares under that selector.
    pub verdict: Verdict,
}

/// The candidate's answer for one pinned selector.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Verdict {
    /// The selector names a method with the same shape and the same request and
    /// response structure, names included, as far as this comparison reads it: each
    /// closure's fields, extensions, real `oneof` grouping and enum values, and, where
    /// a closure reaches `google.protobuf.Any`, the message names its `@type` can
    /// resolve. Options, reserved ranges and the structure of an `Any` payload outside
    /// the closure are not compared.
    Unchanged,
    /// The selector still names a method; these are the differences, in order:
    /// shape, request closure, response closure, range. Each closure's `Any` payload
    /// names follow it.
    Changed(Vec<Change>),
    /// The selector names no method. `same_signature` lists, by selector, the
    /// candidate's methods whose shape and message structure equal the pinned one's
    /// up to type names that neither the wire nor the JSON form can see. They are
    /// listed for a hand-authored choice, never applied.
    Removed {
        /// Structurally equal methods, ordered by selector.
        same_signature: Vec<String>,
    },
}

/// Which message closure a change is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// The request message and what it reaches.
    Request,
    /// The response message and what it reaches.
    Response,
}

/// One difference between a pinned method and the candidate's method of that selector.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Change {
    /// The declared streaming flags differ: the binding would denote another interaction.
    Shape {
        /// The pinned shape.
        pinned: Shape,
        /// The candidate's shape.
        candidate: Shape,
    },
    /// A paired message has another full name. Wire bytes are unchanged. JSON field
    /// names are unchanged too, unless either name is a well-known type with its own
    /// ProtoJSON form (a wrapper, `Any`, `Timestamp` and so on): then the form changes
    /// on input and output. A `google.protobuf.Any` type URL naming the message
    /// changes as well ([`Change::AnyPayload`]).
    MessageRenamed {
        /// The closure.
        side: Side,
        /// The pinned full name.
        pinned: String,
        /// The candidate's full name.
        candidate: String,
    },
    /// A paired enum has another full name. As for messages, the JSON form changes
    /// only to or from `google.protobuf.NullValue`.
    EnumRenamed {
        /// The closure.
        side: Side,
        /// The pinned full name.
        pinned: String,
        /// The candidate's full name.
        candidate: String,
    },
    /// A field of the pinned message `message`, paired by number and name, then by
    /// number, then by name. No candidate field is paired twice.
    Field {
        /// The closure.
        side: Side,
        /// The pinned message's full name.
        message: String,
        /// What differs.
        change: FieldChange,
    },
    /// An extension of the pinned message `message`, paired as fields are. Its names
    /// are its full name and its `[full.name]` JSON member name.
    Extension {
        /// The closure.
        side: Side,
        /// The pinned extended message's full name.
        message: String,
        /// What differs.
        change: FieldChange,
    },
    /// A value of the pinned enum `enumeration`, paired as fields are.
    Value {
        /// The closure.
        side: Side,
        /// The pinned enum's full name.
        enumeration: String,
        /// What differs.
        change: FieldChange,
    },
    /// The closure reaches `google.protobuf.Any`, whose `@type` resolves against the
    /// whole pool (§9.1), and a message of this full name is declared in one pool
    /// only. An `Any` naming it is accepted or rendered under one descriptor and
    /// refused under the other (`Local(ResponseDecode)` for a response). Names only:
    /// which payloads a service sends is not in any descriptor.
    AnyPayload {
        /// The closure.
        side: Side,
        /// The message's full name.
        message: String,
        /// Whether only the pin declares it; otherwise only the candidate does.
        pinned_only: bool,
    },
    /// The candidate method's closure leaves the accepted range: a binding re-pinned
    /// to it would be refused with this error.
    OutOfRange(ResolveError),
}

/// A field's, extension's or enum value's names. An enum value's JSON name is its
/// name. An extension's name is its full name, and its JSON name is `[full.name]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Names {
    /// The protobuf name.
    pub name: String,
    /// The ProtoJSON name.
    pub json_name: String,
}

/// One paired field, extension or enum value.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FieldChange {
    /// Same number, another name.
    Renamed {
        /// The number both sides use.
        number: i64,
        /// The pinned names.
        pinned: Names,
        /// The candidate's names.
        candidate: Names,
    },
    /// Same name, another number.
    Renumbered {
        /// The name both sides use.
        name: String,
        /// The pinned number.
        pinned: i64,
        /// The candidate's number.
        candidate: i64,
    },
    /// Same pairing, another real `oneof` grouping. Each list holds the pinned numbers
    /// of the paired fields that share a `oneof` with this one on that side, itself
    /// included, and is empty outside any `oneof`. A value setting two of them may be
    /// accepted under one descriptor and refused under the other, and the wire keeps
    /// only the last member of a `oneof`. Synthetic proto3 `optional` oneofs are
    /// presence, which [`FieldChange::Retyped`] covers.
    Regrouped {
        /// The pinned number.
        number: i64,
        /// The pinned name.
        name: String,
        /// The pinned grouping.
        pinned: Vec<i64>,
        /// The candidate's grouping, by the paired fields' pinned numbers.
        candidate: Vec<i64>,
    },
    /// Same pairing, another label, presence or type category. For an enum type, the
    /// category says whether the enum is open or closed.
    Retyped {
        /// The pinned number.
        number: i64,
        /// The pinned name.
        name: String,
        /// The pinned form, such as `singular string`.
        pinned: String,
        /// The candidate's form.
        candidate: String,
    },
    /// Pinned, and absent from the candidate.
    Removed {
        /// The pinned number.
        number: i64,
        /// The pinned name.
        name: String,
    },
    /// In the candidate, and absent from the pin.
    Added {
        /// The candidate's number.
        number: i64,
        /// The candidate's name.
        name: String,
    },
}

impl Change {
    /// Whether a pinned peer and a candidate peer could disagree about what some field
    /// or value number means, or whether it is known at all. Conservative for
    /// [`FieldChange::Retyped`] and [`FieldChange::Regrouped`]. Not for
    /// [`Change::AnyPayload`]: the `Any`'s bytes are unchanged; only resolving its
    /// `@type` differs.
    pub fn wire_visible(&self) -> bool {
        match self {
            Self::Shape { .. } => true,
            Self::MessageRenamed { .. }
            | Self::EnumRenamed { .. }
            | Self::AnyPayload { .. }
            | Self::OutOfRange(_) => false,
            Self::Field { change, .. }
            | Self::Extension { change, .. }
            | Self::Value { change, .. } => !matches!(change, FieldChange::Renamed { .. }),
        }
    }

    /// Whether some JSON value could be accepted or rendered under one descriptor and
    /// refused under the other, or rendered under another name or form. Conservative
    /// for [`FieldChange::Retyped`] and [`FieldChange::Regrouped`].
    pub fn name_visible(&self) -> bool {
        match self {
            Self::Shape { .. } | Self::OutOfRange(_) => false,
            Self::MessageRenamed {
                pinned, candidate, ..
            }
            | Self::EnumRenamed {
                pinned, candidate, ..
            } => special_form(pinned) || special_form(candidate),
            Self::AnyPayload { .. } => true,
            Self::Field { change, .. }
            | Self::Extension { change, .. }
            | Self::Value { change, .. } => !matches!(change, FieldChange::Renumbered { .. }),
        }
    }

    /// A type rename that neither the wire nor the JSON form can see.
    fn is_type_rename(&self) -> bool {
        matches!(self, Self::MessageRenamed { .. } | Self::EnumRenamed { .. })
            && !self.name_visible()
    }
}

fn special_form(full_name: &str) -> bool {
    SPECIAL_FORMS.contains(&full_name)
}

/// What a server lists by Server Reflection.
#[derive(Clone, Debug)]
pub struct Reflected {
    /// What it describes. The files can declare services that the server does not list.
    pub catalog: Catalog,
    /// The full names of the services it lists and describes, in order. Reflection's own
    /// are among them where the server says so.
    pub described: Vec<String>,
    /// The full names of services it lists without describing them, in order.
    pub undescribed: Vec<String>,
}

impl Catalog {
    /// Ask the server at `location` for every service it lists. This is
    /// [`GrpcBinding::resolve_reflecting`]'s reflection, with the same refusals before
    /// anything is dialed, consent, metadata, versions and bounds, within one deadline of
    /// `grant`. No method of the server is called.
    pub async fn reflect(location: &DialAddress, grant: &Grant) -> Result<Reflected, ResolveError> {
        let access = Access::authorize(location, grant)?;
        let deadline = Instant::now() + grant.deadline();
        let listed = access.run(&Listing, deadline).await?;
        let (_, pool) = listed.closure.built(deadline).await?;
        Ok(Reflected {
            catalog: Self { pool },
            described: listed.described,
            undescribed: listed.undescribed,
        })
    }

    /// The descriptor of the method `selector` names, matched as the resolver matches it,
    /// for a tool that writes schemas from it.
    pub fn descriptor(&self, selector: &str) -> Result<MethodDescriptor, ResolveError> {
        descriptor::method(&self.pool, selector)
    }

    /// Whether a number that `enumeration` does not declare is refused. An Editions file is
    /// held as proto2, so its `syntax` does not tell.
    pub fn is_closed(enumeration: &EnumDescriptor) -> bool {
        editions::closed(enumeration)
    }

    /// Whether a message leaves `field` out when it holds its default (GRPC-P-05), so that
    /// its absence says nothing more.
    pub fn is_absent_at_default(field: &FieldDescriptor) -> bool {
        !field.supports_presence() || editions::implicit(field)
    }

    /// The JSON name of `field`. The library's own accessor marks one that an earlier field
    /// of the message has too.
    pub fn json_name(field: &FieldDescriptor) -> &str {
        editions::json_name(field).0
    }

    /// Object `content` in the GRPC-D-01 carriage, such as a local descriptor set,
    /// parsed and built exactly as a source's embedded content is.
    pub fn from_content(content: JsonRef<'_>) -> Result<Self, ResolveError> {
        descriptor::pool(content).map(|pool| Self { pool })
    }

    /// The pool `binding` resolved under: its embedded content, or the closure that
    /// reflection returned for it. Nothing is dialed again.
    ///
    /// A reflected pool is not the server's listing. Reflection fetched the file that
    /// declares the bound service, and that file's imports, so [`Self::methods`] and
    /// [`Self::unbound`] leave out services declared in other files. The catalog also
    /// does not record which binding context obtained the pool.
    pub fn of(binding: &GrpcBinding) -> Self {
        Self {
            pool: binding.method().input().parent_pool().clone(),
        }
    }

    /// Every declared method, ordered by selector. Nothing is excluded: which
    /// services are infrastructure is the author's call, not this listing's.
    pub fn methods(&self) -> Vec<Discovered> {
        (self.described().into_iter())
            .map(|(method, _)| method)
            .collect()
    }

    /// [`Self::methods`], each with its descriptor.
    pub fn described(&self) -> Vec<(Discovered, MethodDescriptor)> {
        let mut methods = Vec::new();
        for service in self.pool.services() {
            methods.extend(service.methods());
        }
        let closures = Closures::of(&methods);
        let mut methods: Vec<_> = (methods.into_iter())
            .map(|method| (discovered(&method, closures.check(&method)), method))
            .collect();
        methods.sort_by(|(a, _), (b, _)| a.selector.cmp(&b.selector));
        methods
    }

    /// The method `selector` names, matched as the resolver matches it.
    pub fn select(&self, selector: &str) -> Result<Discovered, ResolveError> {
        descriptor::method(&self.pool, selector).map(|method| {
            let range = descriptor::check_range(&method);
            discovered(&method, range)
        })
    }

    /// The declared methods that no binding in `pinned` selects.
    pub fn unbound(&self, pinned: &[GrpcBinding]) -> Vec<Discovered> {
        let bound: HashSet<String> = pinned.iter().map(|b| selector_of(b.method())).collect();
        self.methods()
            .into_iter()
            .filter(|method| !bound.contains(&method.selector))
            .collect()
    }

    /// [`Self::compare`] for each binding, in the order given.
    pub fn drift(&self, pinned: &[GrpcBinding]) -> Vec<Drift> {
        pinned.iter().map(|binding| self.compare(binding)).collect()
    }

    /// What this catalog declares under `pinned`'s selector, against what `pinned`
    /// resolved to. `pinned` is read, never changed.
    pub fn compare(&self, pinned: &GrpcBinding) -> Drift {
        let method = pinned.method();
        let selector = selector_of(method);
        let verdict = match descriptor::method(&self.pool, &selector) {
            Ok(candidate) => {
                let changes = changes(method, &candidate);
                if changes.is_empty() {
                    Verdict::Unchanged
                } else {
                    Verdict::Changed(changes)
                }
            }
            Err(_) => Verdict::Removed {
                same_signature: self.same_signature(method),
            },
        };
        Drift {
            key: pinned.key().to_owned(),
            selector,
            verdict,
        }
    }

    fn same_signature(&self, pinned: &MethodDescriptor) -> Vec<String> {
        let mut found = Vec::new();
        for service in self.pool.services() {
            for method in service.methods() {
                if changes(pinned, &method).iter().all(Change::is_type_rename) {
                    found.push(selector_of(&method));
                }
            }
        }
        found.sort();
        found
    }
}

fn selector_of(method: &MethodDescriptor) -> String {
    format!("{}/{}", method.parent_service().full_name(), method.name())
}

fn discovered(method: &MethodDescriptor, range: Result<(), ResolveError>) -> Discovered {
    Discovered {
        selector: selector_of(method),
        shape: Shape::of(method),
        request: method.input().full_name().to_owned(),
        response: method.output().full_name().to_owned(),
        range,
    }
}

fn changes(pinned: &MethodDescriptor, candidate: &MethodDescriptor) -> Vec<Change> {
    let mut out = Vec::new();
    let (from, to) = (Shape::of(pinned), Shape::of(candidate));
    if from != to {
        out.push(Change::Shape {
            pinned: from,
            candidate: to,
        });
    }
    closure(Side::Request, pinned.input(), candidate.input(), &mut out);
    closure(
        Side::Response,
        pinned.output(),
        candidate.output(),
        &mut out,
    );
    if let Err(error) = descriptor::check_range(candidate) {
        out.push(Change::OutOfRange(error));
    }
    out
}

/// Pairs two closures from their roots. Each message or enum pair is compared once,
/// so recursive closures terminate. Iterative, as `check_range` is. If either side
/// reaches `google.protobuf.Any`, the pools' payload names follow.
fn closure(
    side: Side,
    pinned: MessageDescriptor,
    candidate: MessageDescriptor,
    out: &mut Vec<Change>,
) {
    let pools = (
        pinned.parent_pool().clone(),
        candidate.parent_pool().clone(),
    );
    let mut walk = Walk {
        side,
        seen: HashSet::new(),
        pending: vec![(pinned, candidate)],
        any: false,
        out,
    };
    while let Some((pinned, candidate)) = walk.pending.pop() {
        walk.message(&pinned, &candidate);
    }
    if walk.any {
        payloads(side, &pools.0, &pools.1, walk.out);
    }
}

/// One closure walk: the type pairs compared so far, the message pairs still to
/// compare, and whether either side has reached `google.protobuf.Any`.
struct Walk<'a> {
    side: Side,
    seen: HashSet<(String, String)>,
    pending: Vec<(MessageDescriptor, MessageDescriptor)>,
    any: bool,
    out: &'a mut Vec<Change>,
}

impl Walk<'_> {
    /// Whether this type pair is new. Message and enum full names share one symbol
    /// space, so one set serves both.
    fn first(&mut self, pinned: &str, candidate: &str) -> bool {
        self.seen.insert((pinned.to_owned(), candidate.to_owned()))
    }

    fn message(&mut self, pinned: &MessageDescriptor, candidate: &MessageDescriptor) {
        if !self.first(pinned.full_name(), candidate.full_name()) {
            return;
        }
        self.any |= pinned.full_name() == ANY || candidate.full_name() == ANY;
        let side = self.side;
        if pinned.full_name() != candidate.full_name() {
            self.out.push(Change::MessageRenamed {
                side,
                pinned: pinned.full_name().to_owned(),
                candidate: candidate.full_name().to_owned(),
            });
        }
        let message = pinned.full_name();
        let fields = |of: &MessageDescriptor| -> Vec<Member> {
            of.fields().map(|field| Member::field(&field)).collect()
        };
        let extensions = |of: &MessageDescriptor| -> Vec<Member> {
            (of.extensions())
                .map(|extension| Member::extension(&extension))
                .collect()
        };
        self.members(
            &|change| Change::Field {
                side,
                message: message.to_owned(),
                change,
            },
            &fields(pinned),
            &fields(candidate),
        );
        self.members(
            &|change| Change::Extension {
                side,
                message: message.to_owned(),
                change,
            },
            &extensions(pinned),
            &extensions(candidate),
        );
    }

    fn enumeration(&mut self, pinned: &EnumDescriptor, candidate: &EnumDescriptor) {
        if !self.first(pinned.full_name(), candidate.full_name()) {
            return;
        }
        let side = self.side;
        if pinned.full_name() != candidate.full_name() {
            self.out.push(Change::EnumRenamed {
                side,
                pinned: pinned.full_name().to_owned(),
                candidate: candidate.full_name().to_owned(),
            });
        }
        let enumeration = pinned.full_name();
        let values = |of: &EnumDescriptor| -> Vec<Member> {
            of.values().map(|value| Member::value(&value)).collect()
        };
        self.members(
            &|change| Change::Value {
                side,
                enumeration: enumeration.to_owned(),
                change,
            },
            &values(pinned),
            &values(candidate),
        );
    }

    /// Reports each difference between paired members through `wrap`, in pinned
    /// order, then the candidate's unpaired members. Paired message types are queued
    /// and paired enum types compared at once, retyped or not.
    fn members(
        &mut self,
        wrap: &dyn Fn(FieldChange) -> Change,
        pinned: &[Member],
        candidate: &[Member],
    ) {
        let partner = pairing(pinned, candidate);
        let (was, now) = oneofs(pinned, candidate, &partner);
        for (old, new) in pinned.iter().zip(&partner) {
            let Some(new) = new.map(|at| &candidate[at]) else {
                self.out.push(wrap(FieldChange::Removed {
                    number: old.number,
                    name: old.names.name.clone(),
                }));
                continue;
            };
            if new.number != old.number {
                self.out.push(wrap(FieldChange::Renumbered {
                    name: old.names.name.clone(),
                    pinned: old.number,
                    candidate: new.number,
                }));
            } else if new.names != old.names {
                self.out.push(wrap(FieldChange::Renamed {
                    number: old.number,
                    pinned: old.names.clone(),
                    candidate: new.names.clone(),
                }));
            }
            let (before, after) = (
                group(&was, old.oneof.as_deref()),
                group(&now, new.oneof.as_deref()),
            );
            if before != after {
                self.out.push(wrap(FieldChange::Regrouped {
                    number: old.number,
                    name: old.names.name.clone(),
                    pinned: before.to_vec(),
                    candidate: after.to_vec(),
                }));
            }
            if new.form != old.form {
                self.out.push(wrap(FieldChange::Retyped {
                    number: old.number,
                    name: old.names.name.clone(),
                    pinned: old.form.clone(),
                    candidate: new.form.clone(),
                }));
            }
            match (&old.kind, &new.kind) {
                (Some(Kind::Message(a)), Some(Kind::Message(b))) => {
                    self.pending.push((a.clone(), b.clone()));
                }
                (Some(Kind::Enum(a)), Some(Kind::Enum(b))) => self.enumeration(a, b),
                _ => {}
            }
        }
        let paired: HashSet<usize> = partner.into_iter().flatten().collect();
        for (at, new) in candidate.iter().enumerate() {
            if !paired.contains(&at) {
                self.out.push(wrap(FieldChange::Added {
                    number: new.number,
                    name: new.names.name.clone(),
                }));
            }
        }
    }
}

/// A field, extension or enum value, as pairing reads it.
struct Member {
    number: i64,
    names: Names,
    /// [`form`]; empty for an enum value.
    form: String,
    /// The message or enum type, compared by structure once paired.
    kind: Option<Kind>,
    /// The real `oneof` a field belongs to, by name. A synthetic proto3 `optional`
    /// oneof is presence, which the form already says.
    oneof: Option<String>,
}

impl Member {
    fn field(field: &FieldDescriptor) -> Self {
        Self {
            number: field.number().into(),
            names: Names {
                name: field.name().to_owned(),
                json_name: editions::json_name(field).0.to_owned(),
            },
            form: form(
                &field.kind(),
                field.is_map(),
                field.is_list(),
                field.cardinality(),
                field.supports_presence() && !editions::implicit(field),
            ),
            kind: Some(field.kind()),
            oneof: (field.containing_oneof())
                .filter(|oneof| !oneof.is_synthetic())
                .map(|oneof| oneof.name().to_owned()),
        }
    }

    fn extension(extension: &ExtensionDescriptor) -> Self {
        Self {
            number: extension.number().into(),
            names: Names {
                name: extension.full_name().to_owned(),
                json_name: extension.json_name().to_owned(),
            },
            form: form(
                &extension.kind(),
                extension.is_map(),
                extension.is_list(),
                extension.cardinality(),
                extension.supports_presence(),
            ),
            kind: Some(extension.kind()),
            oneof: None,
        }
    }

    fn value(value: &EnumValueDescriptor) -> Self {
        Self {
            number: value.number().into(),
            names: Names {
                name: value.name().to_owned(),
                json_name: value.name().to_owned(),
            },
            form: String::new(),
            kind: None,
            oneof: None,
        }
    }
}

/// Pairs each pinned member with at most one candidate member, and never one candidate
/// member twice: same number and name first, so enum aliases keep their own partners;
/// then same number; then same name; each pass among the members still free.
fn pairing(pinned: &[Member], candidate: &[Member]) -> Vec<Option<usize>> {
    let mut numbers: HashMap<i64, Vec<usize>> = HashMap::new();
    let mut names: HashMap<&str, usize> = HashMap::new();
    for (at, member) in candidate.iter().enumerate() {
        numbers.entry(member.number).or_default().push(at);
        names.insert(member.names.name.as_str(), at);
    }
    let mut free = vec![true; candidate.len()];
    let mut partner = vec![None; pinned.len()];
    for pass in 0..3 {
        for (old, slot) in pinned.iter().zip(&mut partner) {
            if slot.is_some() {
                continue;
            }
            let named = (names.get(old.names.name.as_str()).copied()).filter(|&at| free[at]);
            let found = match pass {
                0 => named.filter(|&at| candidate[at].number == old.number),
                1 => (numbers.get(&old.number))
                    .and_then(|all| all.iter().copied().find(|&at| free[at])),
                _ => named,
            };
            if let Some(at) = found {
                free[at] = false;
                *slot = Some(at);
            }
        }
    }
    partner
}

/// By real `oneof` name, the pinned numbers of the paired members in it.
type Groups<'m> = HashMap<&'m str, Vec<i64>>;

/// [`Groups`] under the pin and under the candidate. Both are listed in pinned order,
/// so equal groupings give equal lists.
fn oneofs<'m>(
    pinned: &'m [Member],
    candidate: &'m [Member],
    partner: &[Option<usize>],
) -> (Groups<'m>, Groups<'m>) {
    let (mut was, mut now) = (Groups::new(), Groups::new());
    for (old, new) in pinned.iter().zip(partner) {
        let Some(new) = new.map(|at| &candidate[at]) else {
            continue;
        };
        if let Some(oneof) = &old.oneof {
            was.entry(oneof.as_str()).or_default().push(old.number);
        }
        if let Some(oneof) = &new.oneof {
            now.entry(oneof.as_str()).or_default().push(old.number);
        }
    }
    (was, now)
}

fn group<'g>(groups: &'g Groups<'_>, oneof: Option<&str>) -> &'g [i64] {
    (oneof.and_then(|name| groups.get(name)))
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// The message full names an `Any`'s `@type` resolves under one pool and not the
/// other, in name order. An `Any` resolves against the whole pool (§9.1), not the
/// closure. Names only: a payload both pools declare is compared structurally only
/// where the field closure reaches it.
fn payloads(
    side: Side,
    pinned: &DescriptorPool,
    candidate: &DescriptorPool,
    out: &mut Vec<Change>,
) {
    let names = |pool: &DescriptorPool| -> BTreeSet<String> {
        (pool.all_messages())
            .map(|message| message.full_name().to_owned())
            .collect()
    };
    let (was, now) = (names(pinned), names(candidate));
    for message in was.symmetric_difference(&now) {
        out.push(Change::AnyPayload {
            side,
            message: message.clone(),
            pinned_only: was.contains(message),
        });
    }
}

/// Label, presence and type category. Message and enum types are compared by
/// structure, not here, so a type rename alone is not a retype. An enum is closed
/// when its file is not proto3: an undeclared number is then an unknown field, not
/// a value.
fn form(kind: &Kind, map: bool, list: bool, cardinality: Cardinality, presence: bool) -> String {
    let label = if map {
        "map"
    } else if list {
        "repeated"
    } else if cardinality == Cardinality::Required {
        "required"
    } else if presence {
        "optional"
    } else {
        "singular"
    };
    let kind = match kind {
        Kind::Message(_) => "message".to_owned(),
        Kind::Enum(enumeration) if editions::closed(enumeration) => "closed enum".to_owned(),
        Kind::Enum(_) => "open enum".to_owned(),
        scalar => format!("{scalar:?}").to_lowercase(),
    };
    format!("{label} {kind}")
}

/// Upstream evidence behind the wire/name split, offline: what the pinned descriptor
/// does with bytes a drifted peer produced, and with names a drifted caller used.
#[cfg(test)]
mod tests {
    use openbindings::JsonValue;
    use prost::{Message as _, bytes::Bytes};

    use super::*;
    use crate::protojson;

    const DRIFT: &str = include_str!("../tests/fixtures/drift.json");

    fn json(text: &str) -> JsonValue {
        JsonValue::parse(text).expect("test JSON")
    }

    fn message(set: &str, name: &str) -> MessageDescriptor {
        let fixture = json(DRIFT);
        let content = fixture
            .get("sets")
            .and_then(|sets| sets.get(set))
            .unwrap_or_else(|| panic!("no set {set}"));
        Catalog::from_content(content)
            .unwrap_or_else(|error| panic!("{set}: {error}"))
            .pool
            .get_message_by_name(name)
            .unwrap_or_else(|| panic!("{set}: no {name}"))
    }

    /// Bytes for `input`, encoded under `descriptor` as a peer holding it would.
    fn wire(descriptor: &MessageDescriptor, input: &str) -> Bytes {
        let message = protojson::input_message(descriptor, &json(input)).expect("encodes");
        Bytes::from(message.encode_to_vec())
    }

    fn rendered(descriptor: &MessageDescriptor, wire: Bytes) -> String {
        protojson::json_from_message(descriptor, wire)
            .expect("decodes")
            .text()
            .into_owned()
    }

    fn equal(text: &str, expected: &str) -> bool {
        json(text).semantic_eq(&json(expected)) == Some(true)
    }

    /// Upstream binary semantics: a field number the pin does not declare decodes
    /// as an unknown field, not a failure. The default printer has no form for it.
    #[test]
    fn an_unknown_wire_field_decodes_and_is_not_rendered() {
        let level = message("pinned", "local.b1.StockLevel");
        // count = 7, then field 2 = 5, both varints.
        let shown = rendered(&level, Bytes::from_static(&[0x08, 0x07, 0x10, 0x05]));
        // prost-reflect's serializer skips the unknown-field set.
        assert!(equal(&shown, r#"{"count":7}"#), "{shown}");
    }

    /// Upstream ProtoJSON default, incorporated by GRPC-P-03: an unknown name is
    /// refused. The proto name is accepted beside the JSON name.
    #[test]
    fn an_unknown_input_name_is_refused() {
        let item = message("pinned", "local.b1.Item");
        assert!(protojson::input_message(&item, &json(r#"{"sku":"tea"}"#)).is_ok());
        assert!(protojson::input_message(&item, &json(r#"{"sku":"tea","code":"x"}"#)).is_err());
    }

    /// A rename keeps the wire and moves the name: bytes from a candidate peer
    /// render under the pinned name, and the pin refuses the candidate's name.
    #[test]
    fn a_renamed_field_is_wire_compatible_and_name_visible() {
        let pinned = message("pinned", "local.b1.Item");
        let candidate = message("fields", "local.b1.Item");
        let shown = rendered(&pinned, wire(&candidate, r#"{"code":"tea"}"#));
        assert!(equal(&shown, r#"{"sku":"tea"}"#), "{shown}");
        assert!(protojson::input_message(&pinned, &json(r#"{"code":"tea"}"#)).is_err());
    }

    /// A renumber keeps the name and moves the wire: the same JSON value, encoded
    /// by a candidate peer, reaches the pin as an unknown field and is dropped
    /// without any failure. Only a drift report shows it.
    #[test]
    fn a_renumbered_field_is_name_compatible_and_silently_lost_on_the_wire() {
        let pinned = message("pinned", "local.b1.StockLevel");
        let candidate = message("fields", "local.b1.StockLevel");
        assert!(protojson::input_message(&pinned, &json(r#"{"count":7}"#)).is_ok());
        let shown = rendered(&pinned, wire(&candidate, r#"{"count":7}"#));
        assert!(equal(&shown, "{}"), "{shown}");
    }
}

/// Controls for `mod gaps` below: benign, unrelated changes beside each gap stay
/// `Unchanged`, a plain rename still pairs as a counterpart, and pairing reports one
/// consistent account.
#[cfg(test)]
mod controls {
    use openbindings::JsonValue;

    use super::*;

    const SERVICE: &str = r#""service":[{"name":"S","method":[{"name":"M","inputType":".local.g.Req","outputType":".local.g.Req"}]}]"#;
    const WRAPPERS: &str = r#"{"name":"google/protobuf/wrappers.proto","package":"google.protobuf","syntax":"proto3","messageType":[
        {"name":"Int64Value","field":[{"name":"value","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","jsonName":"value"}]}]}"#;
    const ANY_FILE: &str = r#"{"name":"google/protobuf/any.proto","package":"google.protobuf","syntax":"proto3","messageType":[
        {"name":"Any","field":[
          {"name":"type_url","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"typeUrl"},
          {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_BYTES","jsonName":"value"}]}]}"#;

    /// `files` is the body of `"file": [...]`; `SERVICE` is substituted.
    fn catalog(files: &str) -> Catalog {
        let text = format!(r#"{{"file":[{}]}}"#, files.replace("SERVICE", SERVICE));
        let content = JsonValue::parse(&text).expect("test JSON");
        Catalog::from_content(content.view()).unwrap_or_else(|error| panic!("{error}: {text}"))
    }

    fn method(files: &str, selector: &str) -> MethodDescriptor {
        descriptor::method(&catalog(files).pool, selector).expect(selector)
    }

    fn report(pinned: &str, candidate: &str) -> Vec<Change> {
        changes(
            &method(pinned, "local.g.S/M"),
            &method(candidate, "local.g.S/M"),
        )
    }

    fn unchanged(changes: &[Change]) {
        assert!(changes.is_empty(), "expected Unchanged: {changes:?}");
    }

    /// One `int32` field, in the order and with the `oneof` annotation given.
    fn int32(name: &str, number: u32, oneof: &str) -> String {
        format!(
            r#"{{"name":"{name}","number":{number},"label":"LABEL_OPTIONAL","type":"TYPE_INT32"{oneof},"jsonName":"{name}"}}"#
        )
    }

    fn req(fields: &[String], rest: &str) -> String {
        format!(
            r#"{{"name":"g.proto","package":"local.g","syntax":"proto3",
            "messageType":[{{"name":"Req","field":[{}]{rest}}}], SERVICE}}"#,
            fields.join(",")
        )
    }

    /// A file moved from proto3 to an edition that keeps its presence says the same.
    #[test]
    fn implicit_presence_is_one_form_in_proto3_and_an_edition() {
        let pinned = req(&[int32("x", 1, "")], "");
        let edition = |presence: &str| {
            pinned.replace(
                r#""syntax":"proto3""#,
                &format!(
                    r#""syntax":"editions","edition":"EDITION_2023","options":{{"features":{{"fieldPresence":"{presence}"}}}}"#
                ),
            )
        };
        unchanged(&report(&pinned, &edition("IMPLICIT")));
        assert!(!report(&pinned, &edition("EXPLICIT")).is_empty());
    }

    /// Well-known type control: an unused local copy of a wrapper beside the real one changes
    /// nothing. And a well-known rename is no counterpart, while a plain one is.
    #[test]
    fn a_well_known_type_kept_is_unchanged_and_its_rename_is_no_counterpart() {
        let wrapped = |extra: &str, typed: &str| {
            format!(
                r#"{WRAPPERS}, {{"name":"g.proto","package":"local.g","syntax":"proto3","dependency":["google/protobuf/wrappers.proto"],
                "messageType":[{extra}
                  {{"name":"Req","field":[{{"name":"v","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":"{typed}","jsonName":"v"}}]}}],
                "service":[{{"name":"S","method":[{{"name":"N","inputType":".local.g.Req","outputType":".local.g.Req"}}]}}]}}"#
            )
        };
        let local = r#"{"name":"Int64Value","field":[{"name":"value","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","jsonName":"value"}]},"#;
        let pinned = method(&wrapped("", ".google.protobuf.Int64Value"), "local.g.S/N");
        let kept = method(
            &wrapped(local, ".google.protobuf.Int64Value"),
            "local.g.S/N",
        );
        unchanged(&changes(&pinned, &kept));

        // `same_signature` is what `Removed` lists; called directly, it weighs every
        // candidate method, the like-named one included.
        let copied = catalog(&wrapped(local, ".local.g.Int64Value"));
        assert_eq!(copied.same_signature(&pinned), Vec::<String>::new());
        let plain = |name: &str| {
            format!(
                r#"{{"name":"g.proto","package":"local.g","syntax":"proto3","messageType":[
                  {{"name":"{name}","field":[{{"name":"value","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","jsonName":"value"}}]}},
                  {{"name":"Req","field":[{{"name":"v","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".local.g.{name}","jsonName":"v"}}]}}],
                "service":[{{"name":"S","method":[{{"name":"N","inputType":".local.g.Req","outputType":".local.g.Req"}}]}}]}}"#
            )
        };
        let pinned = method(&plain("Count"), "local.g.S/N");
        assert_eq!(
            catalog(&plain("Total")).same_signature(&pinned),
            ["local.g.S/N"]
        );
    }

    /// Extension control: declaration order, and an extension of a message outside
    /// the closure, change nothing.
    #[test]
    fn extensions_reordered_or_outside_the_closure_are_unchanged() {
        let file = |extensions: &str| {
            format!(
                r#"{{"name":"g.proto","package":"local.g","syntax":"proto2",
                "messageType":[
                  {{"name":"Req","field":[{{"name":"plain","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"plain"}}],
                    "extensionRange":[{{"start":100,"end":200}}]}},
                  {{"name":"Other","extensionRange":[{{"start":100,"end":200}}]}}],
                "extension":[{extensions}],
                SERVICE}}"#
            )
        };
        let extension = |name: &str, number: u32, extendee: &str| {
            format!(
                r#"{{"name":"{name}","number":{number},"label":"LABEL_OPTIONAL","type":"TYPE_INT64","extendee":".local.g.{extendee}","jsonName":"{name}"}}"#
            )
        };
        let pinned =
            file(&[extension("big", 100, "Req"), extension("small", 101, "Req")].join(","));
        let candidate = file(
            &[
                extension("small", 101, "Req"),
                extension("note", 100, "Other"),
                extension("big", 100, "Req"),
            ]
            .join(","),
        );
        unchanged(&report(&pinned, &candidate));
    }

    /// `Any` payload controls: with `Any` reached, reordered messages and a new file with a
    /// service and an enum declare no new payload name. Without `Any`, a removed
    /// message that the closure does not reach changes nothing.
    #[test]
    fn payload_names_count_only_where_any_is_reached() {
        let any = |messages: &str| {
            format!(
                r#"{ANY_FILE}, {{"name":"g.proto","package":"local.g","syntax":"proto3","dependency":["google/protobuf/any.proto"],
                "messageType":[{messages}], SERVICE}}"#
            )
        };
        let request = r#"{"name":"Req","field":[{"name":"a","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Any","jsonName":"a"}]}"#;
        let payload = r#"{"name":"Payload","field":[{"name":"n","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"n"}]}"#;
        let other = r#", {"name":"t.proto","package":"local.t","syntax":"proto3","dependency":["g.proto"],
            "enumType":[{"name":"Mode","value":[{"name":"MODE_UNSPECIFIED","number":0}]}],
            "service":[{"name":"T","method":[{"name":"M","inputType":".local.g.Req","outputType":".local.g.Payload"}]}]}"#;
        let pinned = any(&format!("{request},{payload}"));
        let candidate = any(&format!("{payload},{request}")) + other;
        unchanged(&report(&pinned, &candidate));

        let plain = |messages: &str| {
            format!(
                r#"{{"name":"g.proto","package":"local.g","syntax":"proto3","messageType":[{messages}], SERVICE}}"#
            )
        };
        let counted = r#"{"name":"Req","field":[{"name":"n","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"n"}]}"#;
        unchanged(&report(
            &plain(&format!("{counted},{payload}")),
            &plain(counted),
        ));
    }

    /// `oneof` controls: a renamed `oneof` with reordered members changes nothing, and a
    /// member renumbered inside its `oneof` is a renumber, not a regrouping.
    #[test]
    fn a_oneof_renamed_or_renumbered_within_is_no_regrouping() {
        let member = |name: &str, number: u32| int32(name, number, r#","oneofIndex":0"#);
        let decl = |name: &str| format!(r#","oneofDecl":[{{"name":"{name}"}}]"#);
        let pinned = req(&[member("a", 1), member("b", 2)], &decl("pick"));
        let renamed = req(&[member("b", 2), member("a", 1)], &decl("choice"));
        unchanged(&report(&pinned, &renamed));

        let renumbered = req(&[member("a", 1), member("b", 3)], &decl("pick"));
        let row = |side| Change::Field {
            side,
            message: "local.g.Req".into(),
            change: FieldChange::Renumbered {
                name: "b".into(),
                pinned: 2,
                candidate: 3,
            },
        };
        assert_eq!(
            report(&pinned, &renumbered),
            [row(Side::Request), row(Side::Response)]
        );
    }

    /// A candidate field is paired once. Number pairs first, so `x=1`
    /// pairs with `y=1`; the pinned `y` is then removed, and the candidate's `x=3`
    /// added, rather than `y=1` paired twice.
    #[test]
    fn no_candidate_field_is_paired_twice() {
        let pinned = req(&[int32("x", 1, ""), int32("y", 2, "")], "");
        let candidate = req(&[int32("y", 1, ""), int32("x", 3, "")], "");
        let names = |name: &str| Names {
            name: name.into(),
            json_name: name.into(),
        };
        let rows = |side| {
            let field = |change| Change::Field {
                side,
                message: "local.g.Req".into(),
                change,
            };
            [
                field(FieldChange::Renamed {
                    number: 1,
                    pinned: names("x"),
                    candidate: names("y"),
                }),
                field(FieldChange::Removed {
                    number: 2,
                    name: "y".into(),
                }),
                field(FieldChange::Added {
                    number: 3,
                    name: "x".into(),
                }),
            ]
        };
        let expected: Vec<_> = rows(Side::Request)
            .into_iter()
            .chain(rows(Side::Response))
            .collect();
        assert_eq!(report(&pinned, &candidate), expected);
    }

    /// Enum aliases share a number; each keeps its own partner, whatever the order.
    /// The same values in a closed enum are a retype.
    #[test]
    fn enum_aliases_pair_by_name_and_closedness_is_a_form() {
        let file = |syntax: &str, values: &str| {
            format!(
                r#"{{"name":"e.proto","package":"local.e","syntax":"{syntax}",
                "enumType":[{{"name":"E","options":{{"allowAlias":true}},"value":[{values}]}}]}},
                {{"name":"g.proto","package":"local.g","syntax":"proto2","dependency":["e.proto"],
                "messageType":[{{"name":"Req","field":[{{"name":"e","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".local.e.E","jsonName":"e"}}]}}],
                SERVICE}}"#
            )
        };
        let (a, b, c) = (
            r#"{"name":"A","number":0}"#,
            r#"{"name":"B","number":0}"#,
            r#"{"name":"C","number":1}"#,
        );
        let pinned = file("proto3", &[a, b, c].join(","));
        unchanged(&report(&pinned, &file("proto3", &[a, c, b].join(","))));
        // An edition's enum is open unless it says otherwise.
        let edition = r#"editions","edition":"EDITION_2023"#;
        unchanged(&report(&pinned, &file(edition, &[a, b, c].join(","))));

        let row = |side| Change::Field {
            side,
            message: "local.g.Req".into(),
            change: FieldChange::Retyped {
                number: 1,
                name: "e".into(),
                pinned: "optional open enum".into(),
                candidate: "optional closed enum".into(),
            },
        };
        assert_eq!(
            report(&pinned, &file("proto2", &[a, b, c].join(","))),
            [row(Side::Request), row(Side::Response)]
        );
    }
}

/// Regressions for drift that a walk of message fields alone would miss. Each `gap_`
/// test first asserts an upstream divergence between a pinned and a candidate descriptor
/// (precondition), then that the report covers it, as this module documents:
/// `Verdict::Unchanged` means "same request and response structure", and
/// `Change::name_visible` means "some JSON value could be accepted under one descriptor
/// and refused under the other, or rendered under another name". A failure on the
/// precondition says the upstream behaviour differs, not that the report is wrong.
#[cfg(test)]
mod gaps {
    use openbindings::JsonValue;
    use prost::{Message as _, bytes::Bytes};

    use super::*;
    use crate::protojson;

    const SERVICE: &str = r#""service":[{"name":"S","method":[{"name":"M","inputType":".local.g.Req","outputType":".local.g.Req"}]}]"#;
    const WRAPPERS: &str = r#"{"name":"google/protobuf/wrappers.proto","package":"google.protobuf","syntax":"proto3","messageType":[
        {"name":"Int64Value","field":[{"name":"value","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","jsonName":"value"}]}]}"#;
    const ANY: &str = r#"{"name":"google/protobuf/any.proto","package":"google.protobuf","syntax":"proto3","messageType":[
        {"name":"Any","field":[
          {"name":"type_url","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_STRING","jsonName":"typeUrl"},
          {"name":"value","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_BYTES","jsonName":"value"}]}]}"#;

    fn json(text: &str) -> JsonValue {
        JsonValue::parse(text).expect("test JSON")
    }

    /// `files` is the body of `"file": [...]`; `SERVICE` and `WKT` are substituted.
    fn pool(files: &str, wkt: &str) -> DescriptorPool {
        let text = format!(
            r#"{{"file":[{}]}}"#,
            files.replace("WKT", wkt).replace("SERVICE", SERVICE)
        );
        Catalog::from_content(json(&text).view())
            .unwrap_or_else(|error| panic!("{error}: {text}"))
            .pool
    }

    fn method(pool: &DescriptorPool) -> MethodDescriptor {
        descriptor::method(pool, "local.g.S/M").expect("local.g.S/M")
    }

    fn report(pinned: &DescriptorPool, candidate: &DescriptorPool) -> Vec<Change> {
        changes(&method(pinned), &method(candidate))
    }

    fn accepts(pool: &DescriptorPool, input: &str) -> bool {
        protojson::input_message(&method(pool).input(), &json(input)).is_ok()
    }

    fn wire(pool: &DescriptorPool, input: &str) -> Bytes {
        let message =
            protojson::input_message(&method(pool).input(), &json(input)).expect("encodes");
        Bytes::from(message.encode_to_vec())
    }

    fn rendered(pool: &DescriptorPool, wire: Bytes) -> JsonValue {
        protojson::json_from_message(&method(pool).output(), wire).expect("decodes")
    }

    fn equal(value: &JsonValue, expected: &str) -> bool {
        value.semantic_eq(&json(expected)) == Some(true)
    }

    /// ProtoJSON keys well-known forms on the full name, so a structurally equal local
    /// copy of a wrapper is a different JSON shape on input and output. The report must
    /// hold a name-visible change.
    #[test]
    fn gap_well_known_type_rename_changes_the_json_form() {
        let pinned = pool(
            r#"WKT, {"name":"g.proto","package":"local.g","syntax":"proto3","dependency":["google/protobuf/wrappers.proto"],
                "messageType":[{"name":"Req","field":[{"name":"v","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Int64Value","jsonName":"v"}]}],
                SERVICE}"#,
            WRAPPERS,
        );
        let candidate = pool(
            r#"{"name":"g.proto","package":"local.g","syntax":"proto3",
                "messageType":[
                  {"name":"Int64Value","field":[{"name":"value","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT64","jsonName":"value"}]},
                  {"name":"Req","field":[{"name":"v","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".local.g.Int64Value","jsonName":"v"}]}],
                SERVICE}"#,
            "",
        );
        // Precondition: same bytes, different JSON on both sides of the codec.
        assert!(accepts(&pinned, r#"{"v":"5"}"#) && !accepts(&candidate, r#"{"v":"5"}"#));
        let bytes = Bytes::from_static(&[0x0a, 0x02, 0x08, 0x05]);
        assert!(equal(&rendered(&pinned, bytes.clone()), r#"{"v":"5"}"#));
        assert!(equal(
            &rendered(&candidate, bytes),
            r#"{"v":{"value":"5"}}"#
        ));

        let changes = report(&pinned, &candidate);
        assert!(
            changes.iter().any(Change::name_visible),
            "the JSON form changed, but no change is name-visible: {changes:?}"
        );
    }

    /// Extensions of a closure message are read and written by the codec
    /// (`[local.g.big]`), though `fields()` does not list them. Renumbering one loses the
    /// value on the wire exactly as `FieldChange::Renumbered` does.
    #[test]
    fn gap_extension_drift_is_reported() {
        let file = |number: u32| {
            format!(
                r#"{{"name":"g.proto","package":"local.g","syntax":"proto2",
                "messageType":[{{"name":"Req","field":[{{"name":"plain","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"plain"}}],
                  "extensionRange":[{{"start":100,"end":200}}]}}],
                "extension":[{{"name":"big","number":{number},"label":"LABEL_OPTIONAL","type":"TYPE_INT64","extendee":".local.g.Req","jsonName":"big"}}],
                SERVICE}}"#
            )
        };
        let (pinned, candidate) = (pool(&file(100), ""), pool(&file(101), ""));
        let input = r#"{"[local.g.big]":"5"}"#;
        // Precondition: both accept the name; the candidate's bytes are lost to the pin.
        assert!(accepts(&pinned, input) && accepts(&candidate, input));
        assert!(!equal(&rendered(&pinned, wire(&pinned, input)), "{}"));
        assert!(equal(&rendered(&pinned, wire(&candidate, input)), "{}"));

        let changes = report(&pinned, &candidate);
        assert!(
            !changes.is_empty(),
            "an extension was renumbered, but the verdict is Unchanged"
        );
    }

    /// An `Any`'s `@type` resolves against the whole pool (§9.1), so its payload
    /// types sit outside the field closure that `closure` pairs. Removing one turns an
    /// accepted input into a refusal, and a response into `Local(ResponseDecode)`.
    #[test]
    fn gap_any_payload_drift_is_reported() {
        let file = |payload: &str| {
            format!(
                r#"WKT, {{"name":"g.proto","package":"local.g","syntax":"proto3","dependency":["google/protobuf/any.proto"],
                "messageType":[
                  {{"name":"Req","field":[{{"name":"a","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".google.protobuf.Any","jsonName":"a"}}]}}
                  {payload}],
                SERVICE}}"#
            )
        };
        let pinned = pool(
            &file(
                r#", {"name":"Payload","field":[{"name":"n","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"n"}]}"#,
            ),
            ANY,
        );
        let candidate = pool(&file(""), ANY);
        let input = r#"{"a":{"@type":"type.googleapis.com/local.g.Payload","n":1}}"#;
        // Precondition.
        assert!(accepts(&pinned, input) && !accepts(&candidate, input));

        let changes = report(&pinned, &candidate);
        assert!(
            !changes.is_empty(),
            "an Any payload type was removed, but the verdict is Unchanged"
        );
    }

    /// A field's form alone cannot tell a message field from one in a real `oneof`: both
    /// support presence. ProtoJSON refuses two members of one oneof, and the wire keeps
    /// only the last.
    #[test]
    fn gap_oneof_membership_is_reported() {
        let file = |oneof: &str, decl: &str| {
            format!(
                r#"{{"name":"g.proto","package":"local.g","syntax":"proto3",
                "messageType":[
                  {{"name":"Inner"}},
                  {{"name":"Req","field":[
                    {{"name":"a","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".local.g.Inner"{oneof},"jsonName":"a"}},
                    {{"name":"b","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_MESSAGE","typeName":".local.g.Inner"{oneof},"jsonName":"b"}}]{decl}}}],
                SERVICE}}"#
            )
        };
        let pinned = pool(&file("", ""), "");
        let candidate = pool(
            &file(r#","oneofIndex":0"#, r#","oneofDecl":[{"name":"pick"}]"#),
            "",
        );
        let input = r#"{"a":{},"b":{}}"#;
        // Precondition.
        assert!(accepts(&pinned, input) && !accepts(&candidate, input));

        let changes = report(&pinned, &candidate);
        assert!(
            !changes.is_empty(),
            "two fields moved into one oneof, but the verdict is Unchanged"
        );
    }

    /// Both files say only `editions`; the features say what differs.
    #[test]
    fn what_a_feature_changes_is_reported() {
        let file = |presence: &str, held: &str| {
            let file = format!(
                r#"{{"name":"g.proto","package":"local.g","syntax":"editions","edition":"EDITION_2023",
                "messageType":[{{"name":"Req","field":[
                    {{"name":"n","number":1,"label":"LABEL_OPTIONAL","type":"TYPE_INT32","jsonName":"n","options":{{"features":{{"fieldPresence":"{presence}"}}}}}},
                    {{"name":"e","number":2,"label":"LABEL_OPTIONAL","type":"TYPE_ENUM","typeName":".local.g.E","jsonName":"e"}}]}}],
                "enumType":[{{"name":"E","value":[{{"name":"ZERO","number":0}}],"options":{{"features":{{"enumType":"{held}"}}}}}}],
                SERVICE}}"#
            );
            pool(&file, "")
        };
        let pinned = file("EXPLICIT", "OPEN");
        assert_eq!(report(&pinned, &file("EXPLICIT", "OPEN")), []);
        assert_ne!(report(&pinned, &file("IMPLICIT", "OPEN")), []);
        assert_ne!(report(&pinned, &file("EXPLICIT", "CLOSED")), []);
    }
}
