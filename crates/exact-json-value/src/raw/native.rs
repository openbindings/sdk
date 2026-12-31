//! Private feasibility prototype. Project directly into the existing arena.
//! Compact offsets count separators and escapes but never write them at capture.
use super::*;
use crate::{JsonRef, JsonValue};
use base64::prelude::*;
use std::sync::OnceLock;

#[derive(Debug, Default)]
pub(super) struct Storage {
    integers: Vec<Integer>,
    numbers: Vec<(Id, Range<usize>)>,
    digits: String,
    bytes: Vec<(Id, Binary)>,
}
#[derive(Debug)]
struct Integer {
    // Store the node ID alongside the number to avoid padding a separate
    // (Id, Integer) pair. Capture already computes the token width.
    id: Id,
    negative: bool,
    magnitude: u128,
    width: u8,
    decimal: OnceLock<[u8; 40]>,
}
/// One integer's record; its decimal digits are inline, never a separate buffer.
pub(crate) const INTEGER_RECORD: usize = size_of::<Integer>();
/// One other number's record: its node and the range of its digits.
pub(crate) const NUMBER_RECORD: usize = size_of::<(Id, Range<usize>)>();
/// One byte-backed string's record and the header `Storage::retained` counts
/// for the buffer it shares.
pub(crate) const OCTET_RECORD: usize = size_of::<(Id, Binary)>() + SHARED_HEADER;
const SHARED_HEADER: usize = 2 * size_of::<usize>();
// A shared buffer's whole allocation: its counts, then its bytes, padded to
// the counts' alignment as `Arc<[u8]>` lays them out.
fn shared_allocation(len: usize) -> usize {
    (SHARED_HEADER + len).next_multiple_of(align_of::<std::sync::atomic::AtomicUsize>())
}
/// The storage a native owner keeps in a box of its own.
pub(crate) const STORAGE: usize = size_of::<Storage>();
/// The boxed builder, an arena and storage inline, which a build holds until
/// both are moved into their owner.
pub(crate) const BUILDER: usize = size_of::<Builder>();
/// The fewest member names an indexed object has, each its own.
pub(crate) const INDEXED_NAMES: usize = INDEX_MIN_MEMBERS;
impl Integer {
    fn text(&self) -> &str {
        let digits = self.decimal.get_or_init(|| {
            #[cfg(test)]
            crate::probe::numeral();
            let mut buf = itoa::Buffer::new();
            let s = if self.negative {
                buf.format(self.magnitude.wrapping_neg() as i128)
            } else {
                buf.format(self.magnitude)
            };
            let mut out = [0; 40];
            out[..s.len()].copy_from_slice(s.as_bytes());
            debug_assert_eq!(s.len(), usize::from(self.width));
            out
        });
        std::str::from_utf8(&digits[..usize::from(self.width)]).unwrap()
    }
}
#[derive(Debug)]
pub(super) struct Binary {
    raw: Arc<[u8]>,
}
impl Arena {
    pub(crate) fn logical_string(&self, id: Id) -> Option<std::borrow::Cow<'_, str>> {
        if let Some(bytes) = self.octets(id) {
            #[cfg(test)]
            crate::probe::encoded();
            return Some(std::borrow::Cow::Owned(BASE64_STANDARD.encode(bytes)));
        }
        self.string(id).map(std::borrow::Cow::Borrowed)
    }
}
impl Storage {
    pub(super) fn binary(&self, id: Id) -> Option<&Binary> {
        self.bytes
            .binary_search_by_key(&id, |p| p.0)
            .ok()
            .map(|at| &self.bytes[at].1)
    }
    fn integer(&self, id: Id) -> Option<&Integer> {
        // Consecutive integers (for example a list) have consecutive node
        // IDs. Check the predicted entry itself, even for sparse owners.
        let first = self.integers.first()?.id;
        if let Some(integer) = self.integers.get(id.checked_sub(first)?)
            && integer.id == id
        {
            return Some(integer);
        }
        self.integers
            .binary_search_by_key(&id, |integer| integer.id)
            .ok()
            .map(|at| &self.integers[at])
    }
    pub(super) fn number(&self, id: Id) -> Option<&str> {
        if let Some(i) = self.integer(id) {
            return Some(i.text());
        }
        self.numbers
            .binary_search_by_key(&id, |p| p.0)
            .ok()
            .map(|at| &self.digits[self.numbers[at].1.clone()])
    }
    pub(super) fn retained(&self) -> usize {
        size_of::<Self>()
            + crate::backend::vec_bytes(&self.integers)
            + crate::backend::vec_bytes(&self.numbers)
            + self.digits.capacity()
            + crate::backend::vec_bytes(&self.bytes)
            + self
                .bytes
                .iter()
                .map(|(_, b)| shared_allocation(b.raw.len()))
                .sum::<usize>()
    }
}
pub(crate) struct Builder {
    arena: Arena,
    native: Storage,
    pending: Vec<u32>,
    open: u32,
    pub(crate) offset: usize,
    key: bool,
    invalid: bool,
}
impl Arena {
    pub(crate) fn is_native(&self) -> bool {
        self.native.is_some()
    }
    pub(crate) fn contains_octets(&self, id: Id) -> bool {
        let Some(storage) = self.native.as_ref() else {
            return false;
        };
        let next = storage.bytes.partition_point(|&(n, _)| n < id);
        storage
            .bytes
            .get(next)
            .is_some_and(|&(n, _)| self.nodes[n].span.start < self.nodes[id].span.end)
    }
    pub(crate) fn octets(&self, id: Id) -> Option<&[u8]> {
        Some(&self.native.as_ref()?.binary(id)?.raw)
    }
}
impl Builder {
    pub(crate) fn new() -> Self {
        Self {
            arena: Arena::new(Box::default()),
            native: Storage::default(),
            pending: Vec::new(),
            open: NO_PARENT,
            offset: 0,
            key: false,
            invalid: false,
        }
    }
    fn node(&mut self, kind: Kind, len: usize) {
        let id = self.arena.nodes.len() as u32;
        if self.open != NO_PARENT {
            if self.key || matches!(self.arena.nodes[self.open as Id].kind, Kind::Array { .. }) {
                self.pending.push(id);
            }
        } else if id != 0 {
            self.invalid = true
        }
        self.arena.nodes.push(Node {
            kind,
            parent: self.open,
            span: self.offset..self.offset + len,
        });
        self.offset += len;
        self.key = false;
    }
    pub(crate) fn string(&mut self, value: &str, max: usize) -> bool {
        let mut len = 2usize;
        for b in value.bytes() {
            len = len.saturating_add(match b {
                b'"' | b'\\' => 2,
                0..=31 => 6,
                _ => 1,
            });
            if len > max - self.offset {
                return false;
            }
        }
        if len > max - self.offset {
            return false;
        }
        let text = Text(self.arena.decoded_ends.len() as u32);
        self.arena.decoded.push_str(value);
        self.arena.decoded_ends.push(self.arena.decoded.len());
        self.node(
            Kind::String {
                text,
                name: self.key,
            },
            len,
        );
        true
    }
    pub(crate) fn integer(&mut self, negative: bool, magnitude: u128, max: usize) -> bool {
        let len = 1 + usize::from(negative) + magnitude.checked_ilog10().unwrap_or(0) as usize;
        if len > max - self.offset {
            return false;
        }
        self.native.integers.push(Integer {
            id: self.arena.nodes.len(),
            negative,
            magnitude,
            // At most 39 digits and a sign, including i128::MIN.
            width: len as u8,
            decimal: OnceLock::new(),
        });
        self.node(
            Kind::Number(Numeral::Whole {
                negative: negative && magnitude != 0,
            }),
            len,
        );
        true
    }
    pub(crate) fn bytes(&mut self, value: &[u8], max: usize) -> bool {
        self.binary(value.len(), || value.into(), max)
    }
    pub(crate) fn share_bytes(&mut self, source: JsonRef<'_>, max: usize) -> bool {
        let bytes = &source
            .owner
            .native
            .as_ref()
            .unwrap()
            .binary(source.id)
            .unwrap()
            .raw;
        self.binary(bytes.len(), || Arc::clone(bytes), max)
    }
    fn binary(&mut self, size: usize, get: impl FnOnce() -> Arc<[u8]>, max: usize) -> bool {
        let Some(len) = size
            .div_ceil(3)
            .checked_mul(4)
            .and_then(|v| v.checked_add(2))
        else {
            return false;
        };
        if len > max - self.offset {
            return false;
        }
        self.native
            .bytes
            .push((self.arena.nodes.len(), Binary { raw: get() }));
        self.node(
            Kind::String {
                text: Text::SOURCE,
                name: false,
            },
            len,
        );
        true
    }
    // Validate computed digits with the exact parser's scanner. Do not
    // construct a temporary value or treat an arbitrary string as a token.
    pub(crate) fn scan(&mut self, text: &str) -> Option<Numeral> {
        let Some(&first @ (b'-' | b'0'..=b'9')) = text.as_bytes().first() else {
            return None;
        };
        let mut parser = Parser {
            out: &mut self.arena,
            source: Source::trusted(text),
            pos: 0,
            open: NO_PARENT,
            state: 0,
            depth: 0,
            envelopes: None,
            exempt: 0,
            pending: Vec::new(),
            limits: Limits::default(),
        };
        let shape = parser.scan_number(first).ok()?;
        (parser.pos == text.len()).then_some(shape)
    }
    pub(crate) fn number(&mut self, text: &str, shape: Numeral) {
        let pos = self.native.digits.len();
        self.native.digits.push_str(text);
        self.native
            .numbers
            .push((self.arena.nodes.len(), pos..pos + text.len()));
        self.node(Kind::Number(shape), text.len())
    }
    // Only internal emission events reach here. No user strings are tokenized.
    pub(crate) fn token(&mut self, t: &[u8]) {
        match t {
            b"{" | b"[" => {
                let first = self.pending.len() as u32
                    + u32::from(
                        self.open != NO_PARENT
                            && matches!(self.arena.nodes[self.open as Id].kind, Kind::Array { .. }),
                    );
                let object = t == b"{";
                self.node(
                    if object {
                        Kind::Object { first, len: 0 }
                    } else {
                        Kind::Array { first, len: 0 }
                    },
                    1,
                );
                self.open = (self.arena.nodes.len() - 1) as u32;
                self.key = object;
            }
            b"}" | b"]" => {
                self.offset += 1;
                let mut index = Parser {
                    out: &mut self.arena,
                    source: Source::trusted(""),
                    pos: self.offset,
                    open: self.open,
                    state: 0,
                    depth: 1,
                    envelopes: None,
                    exempt: 0,
                    pending: std::mem::take(&mut self.pending),
                    limits: Limits::default(),
                };
                index.close(self.open as Id, t == b"}");
                self.pending = index.pending;
                self.open = index.open;
                self.key = false;
            }
            b":" => {
                self.key = false;
                self.offset += 1
            }
            b"," => {
                self.key = matches!(self.arena.nodes[self.open as Id].kind, Kind::Object { .. });
                self.offset += 1
            }
            b"true" | b"false" => self.node(Kind::Bool(t == b"true"), t.len()),
            b"null" => self.node(Kind::Null, 4),
            _ => {
                let text = std::str::from_utf8(t).unwrap();
                let shape = self.scan(text).expect("validated numeric token");
                self.number(text, shape)
            }
        }
    }
    pub(crate) fn finish(mut self, nodes: usize) -> Option<JsonValue> {
        if self.invalid || self.open != NO_PARENT || nodes == 0 || nodes != self.arena.nodes.len() {
            return None;
        }
        let mut index = Parser {
            out: &mut self.arena,
            source: Source::trusted(""),
            pos: self.offset,
            open: self.open,
            state: 0,
            depth: 0,
            envelopes: None,
            exempt: 0,
            pending: self.pending,
            limits: Limits::default(),
        };
        index.finish();
        // A shrink may allocate before releasing the old buffer. Limit each
        // possible temporary destination and skip small or nearly full ones.
        // Larger values remain valid and simply keep the existing allocation.
        fn worth_trimming<T>(items: &[T], capacity: usize) -> bool {
            (4096..=2 * 1024 * 1024).contains(&std::mem::size_of_val(items))
                && capacity - items.len() >= capacity / 4
        }
        if worth_trimming(&self.arena.nodes, self.arena.nodes.capacity()) {
            self.arena.nodes.shrink_to_fit();
        }
        if worth_trimming(self.arena.decoded.as_bytes(), self.arena.decoded.capacity()) {
            self.arena.decoded.shrink_to_fit();
        }
        if worth_trimming(&self.arena.decoded_ends, self.arena.decoded_ends.capacity()) {
            self.arena.decoded_ends.shrink_to_fit();
        }
        if worth_trimming(&self.native.integers, self.native.integers.capacity()) {
            self.native.integers.shrink_to_fit();
        }
        self.arena.native = Some(Box::new(self.native));
        Some(JsonValue {
            owner: Arc::new(self.arena),
            id: 0,
        })
    }
}

impl<'a> JsonRef<'a> {
    pub fn encoded_len(self) -> usize {
        self.owner.nodes[self.id].span.len()
    }
    pub(crate) fn integer_parts(self) -> Option<(bool, u128)> {
        let i = self.owner.native.as_ref()?.integer(self.id)?;
        Some((i.negative, i.magnitude))
    }
    pub fn native_octets(self) -> Option<&'a [u8]> {
        Some(&self.owner.native.as_ref()?.binary(self.id)?.raw)
    }
}
impl JsonValue {
    pub fn encoded_len(&self) -> usize {
        self.view().encoded_len()
    }
}

/// What a native owner holds, buffer by buffer, as [`Arena::retained_bytes`]
/// counts it beside the owner's counts, arena and boxed storage.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct Held {
    /// Capacities of the node records and of the items list.
    pub nodes: usize,
    pub items: usize,
    /// Every per-node vector's bytes by capacity, each shared octet buffer's
    /// counted header included.
    pub per_node: usize,
    /// Decoded text and digits by capacity, shared octets by their padded length.
    pub payload: usize,
    /// What a native build never writes: source text, repeated names,
    /// unpaired strings and position checkpoints.
    pub unused: usize,
}
#[cfg(test)]
impl Arena {
    pub(crate) fn native_held(&self) -> Held {
        use crate::backend::vec_bytes;
        let native = self.native.as_ref().expect("a native owner");
        let checkpoints = size_of_val(
            self.positions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .checkpoints
                .as_ref(),
        );
        Held {
            nodes: self.nodes.capacity(),
            items: self.items.capacity(),
            per_node: vec_bytes(&self.nodes)
                + vec_bytes(&self.items)
                + vec_bytes(&self.decoded_ends)
                + vec_bytes(&native.integers)
                + vec_bytes(&native.numbers)
                + vec_bytes(&native.bytes)
                + native.bytes.len() * SHARED_HEADER
                + vec_bytes(&self.member_indexes)
                + vec_bytes(&self.member_slots),
            payload: self.decoded.capacity()
                + native.digits.capacity()
                + native
                    .bytes
                    .iter()
                    .map(|(_, b)| shared_allocation(b.raw.len()) - SHARED_HEADER)
                    .sum::<usize>(),
            unused: self.source.len()
                + vec_bytes(&self.duplicates)
                + vec_bytes(&self.unpaired)
                + checkpoints,
        }
    }
}
