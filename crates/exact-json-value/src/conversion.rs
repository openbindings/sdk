//! Checked, bounded admission from the Serde data model into exact JSON.
use crate::{JsonKind, JsonLimits, JsonValue};
use serde::{
    Serialize, Serializer,
    ser::{self, SerializeMap, SerializeSeq},
};
use std::{borrow::Cow, cell::Cell, collections::BTreeSet, fmt};
const DIAGNOSTIC_LIMIT: usize = 4096;
const SERDE_MAX_DEPTH: usize = 128;
// Qualified against the pinned serde_json arbitrary_precision Number protocol.
const NUMBER_TOKEN: &str = "$serde_json::private::Number";
const RAW_TOKEN: &str = "$serde_json::private::RawValue";
/// The newtype name `JsonValue`'s `Serialize` writes its exact text under.
pub(crate) const EXACT_TOKEN: &str = "$openbindings::exact";
/// The payload `JsonValue`'s `Serialize` hands its serializer under the
/// exact newtype name: the value, exported as JSON only when a serializer
/// serializes this payload, and written through serde_json's RawValue
/// protocol so serde_json serializers copy it verbatim. The export borrows
/// parsed text and is owned by this call for a native value; nothing is
/// retained on the value.
pub(crate) struct ExactText<'a>(pub(crate) &'a JsonValue);
impl Serialize for ExactText<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let text = self.0.export_json();
        // A serializer that did not take this payload's own offer gets the
        // RawValue protocol written from the export, as serde_json's RawValue
        // writes it. The export is already exact JSON; serde_json's reparse
        // refuses some of it, such as an object whose member spells the private
        // name, which would end a dropped wrapper as the serializer's own error
        // before the conversion's map key can refuse it.
        if own_offer_pending(self) {
            use ser::SerializeStruct;
            let mut raw = serializer.serialize_struct(RAW_TOKEN, 1)?;
            raw.serialize_field(RAW_TOKEN, &*text)?;
            return raw.end();
        }
        let raw: &serde_json::value::RawValue =
            serde_json::from_str(&text).map_err(ser::Error::custom)?;
        raw.serialize(serializer)
    }
}

thread_local! {
    // How many checked conversions are running on this thread. A `usize` cell
    // has no destructor, so it stays readable while thread-locals are torn down.
    static CONVERTING: Cell<usize> = const { Cell::new(0) };
    // The value whose `Serialize` call is running inside a checked conversion
    // on this thread, with the address of the `ExactText` it hands its
    // serializer and the conversion depth it was offered at. This slot has a
    // destructor; it is only reached through `try_with`, and an inaccessible
    // slot means no offer.
    static OFFERED: Cell<Option<(usize, usize, JsonValue)>> = const { Cell::new(None) };
}
/// Marks a checked conversion as running on this thread until dropped.
struct Converting(bool);
impl Converting {
    fn enter() -> Self {
        Self(CONVERTING.try_with(|n| n.set(n.get() + 1)).is_ok())
    }
}
impl Drop for Converting {
    fn drop(&mut self) {
        if self.0 {
            let _ = CONVERTING.try_with(|n| n.set(n.get() - 1));
        }
    }
}
/// Offers a value to a checked conversion until dropped. Outside a checked
/// conversion on this thread it does nothing: no clone and no access to the
/// offer slot, so other serializers see `JsonValue` serialize as before.
pub(crate) struct Offer(Option<Option<(usize, usize, JsonValue)>>);
impl Offer {
    pub(crate) fn new(value: &JsonValue, payload: &ExactText<'_>) -> Self {
        let depth = CONVERTING.try_with(Cell::get).unwrap_or(0);
        if depth == 0 {
            return Self(None);
        }
        let address = std::ptr::from_ref(payload).addr();
        Self(
            OFFERED
                .try_with(|slot| slot.replace(Some((address, depth, value.clone()))))
                .ok(),
        )
    }
}
impl Drop for Offer {
    fn drop(&mut self) {
        if let Some(previous) = self.0.take() {
            let _ = OFFERED.try_with(|slot| slot.set(previous));
        }
    }
}
/// The offered value, taken only when `payload` is at the offered address and
/// its type's name is `ExactText`'s. Another type at that address (a wrapper
/// whose first field is the payload, or a zero-sized value) has another name,
/// and a second copy of this crate in one program has its own offer slot.
fn take_offer<T: ?Sized>(payload: &T) -> Option<JsonValue> {
    if std::any::type_name::<T>() != std::any::type_name::<ExactText<'static>>() {
        return None;
    }
    let address = std::ptr::from_ref(payload).cast::<()>().addr();
    OFFERED
        .try_with(|slot| match slot.take() {
            Some((offered, _, value)) if offered == address => Some(value),
            other => {
                slot.set(other);
                None
            }
        })
        .ok()
        .flatten()
}
/// Whether a value offered by the conversion running at this depth is still
/// waiting for its payload. A serializer that drops the exact newtype wrapper,
/// as Serde's flatten does, passes the payload's RawValue protocol on as an
/// ordinary map entry, so the private name reaches a map key while the offer
/// is pending. An offer left by an enclosing conversion has a lower depth and
/// does not count.
fn offer_pending() -> bool {
    pending_at(None)
}
/// Whether `payload`'s own offer is still waiting at this depth: the
/// serializer handed the payload did not take it. Outside a checked conversion
/// this reads no offer slot.
fn own_offer_pending(payload: &ExactText<'_>) -> bool {
    pending_at(Some(std::ptr::from_ref(payload).addr()))
}
fn pending_at(address: Option<usize>) -> bool {
    let depth = CONVERTING.try_with(Cell::get).unwrap_or(0);
    if depth == 0 {
        return false;
    }
    OFFERED
        .try_with(|slot| {
            let offered = slot.take();
            let pending = matches!(&offered, Some((offered, at, _))
                if *at == depth && address.is_none_or(|a| a == *offered));
            slot.set(offered);
            pending
        })
        .unwrap_or(false)
}

/// Stable reasons why a Serde value could not enter the JSON value model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ValueConversionErrorKind {
    /// A serializer emitted NaN or infinity, which JSON cannot represent.
    NonFiniteNumber,
    /// An object map key cannot be represented as a JSON string.
    NonStringKey,
    /// A serializer emitted repeated names, which this conversion refuses rather than overwriting.
    DuplicateKey,
    /// The serializer requested a representation outside the supported exact conversion profile.
    UnsupportedRepresentation,
    /// Serialization or parsing exceeded a finite conversion limit.
    Limit,
    /// The caller's serializer returned an error.
    Serialization,
}
/// An owned diagnostic. `Display` states the SDK's own reason for a refusal,
/// such as the limit a value exceeds; a custom serializer's error text is
/// available only through `message`.
#[derive(Clone, PartialEq, Eq)]
pub struct ValueConversionError {
    kind: ValueConversionErrorKind,
    pointer: Option<String>,
    message: String,
    // Whether `message` is the SDK's own text rather than a serializer's.
    own_message: bool,
    message_truncated: bool,
    path_omitted_for_limit: bool,
}
impl ValueConversionError {
    /// Return the stable extensible conversion-failure category.
    pub fn kind(&self) -> ValueConversionErrorKind {
        self.kind
    }
    /// Emitted JSON pointer; `Some("")` is the root. Never a draft-field path.
    pub fn pointer(&self) -> Option<&str> {
        self.pointer.as_deref()
    }
    /// Borrow diagnostic text: the SDK's reason for its own refusal, which `Display` states too, or the error text a caller's serializer provided, which `Debug` and `Display` omit; treat it as untrusted display data.
    pub fn message(&self) -> &str {
        &self.message
    }
    /// Whether the diagnostic message exceeded its 4096-byte UTF-8 retention limit.
    pub fn message_truncated(&self) -> bool {
        self.message_truncated
    }
    /// Whether the emitted-value pointer was omitted because its escaped spelling exceeded 4096 bytes; omission never means root.
    pub fn path_omitted_for_limit(&self) -> bool {
        self.path_omitted_for_limit
    }
    fn new(kind: ValueConversionErrorKind, message: &str) -> Self {
        Self {
            kind,
            pointer: None,
            message: message.into(),
            own_message: true,
            message_truncated: false,
            path_omitted_for_limit: false,
        }
    }
}
impl fmt::Debug for ValueConversionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValueConversionError")
            .field("kind", &self.kind)
            .field("message_truncated", &self.message_truncated)
            .field("path_omitted_for_limit", &self.path_omitted_for_limit)
            .finish_non_exhaustive()
    }
}
impl fmt::Display for ValueConversionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.own_message {
            write!(f, "JSON value conversion failed: {}", self.message)
        } else {
            f.write_str("JSON value conversion failed: the value's serializer returned an error")
        }
    }
}
impl std::error::Error for ValueConversionError {}
struct BoundedMessage {
    text: String,
    limit: usize,
    truncated: bool,
}
impl fmt::Write for BoundedMessage {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        if self.truncated {
            return Err(fmt::Error);
        }
        let remaining = self.limit - self.text.len();
        if value.len() <= remaining {
            self.text.push_str(value);
            return Ok(());
        }
        let mut end = remaining;
        while !value.is_char_boundary(end) {
            end -= 1;
        }
        self.text.push_str(&value[..end]);
        self.truncated = true;
        Err(fmt::Error)
    }
}
fn capture(
    value: &(impl fmt::Display + ?Sized),
    limit: usize,
) -> Result<String, ValueConversionError> {
    use fmt::Write;
    let mut output = BoundedMessage {
        text: String::new(),
        limit,
        truncated: false,
    };
    let result = write!(&mut output, "{value}");
    if output.truncated {
        return Err(ValueConversionError::new(
            ValueConversionErrorKind::Limit,
            "formatted string exceeds byte limit",
        ));
    }
    result.map_err(|_| {
        ValueConversionError::new(ValueConversionErrorKind::Serialization, "formatter failed")
    })?;
    Ok(output.text)
}
impl ser::Error for ValueConversionError {
    fn custom<T: fmt::Display>(value: T) -> Self {
        use fmt::Write;
        let mut message = BoundedMessage {
            text: String::new(),
            limit: DIAGNOSTIC_LIMIT,
            truncated: false,
        };
        let _ = write!(&mut message, "{value}");
        Self {
            kind: ValueConversionErrorKind::Serialization,
            pointer: None,
            message: message.text,
            own_message: false,
            message_truncated: message.truncated,
            path_omitted_for_limit: false,
        }
    }
}
struct State {
    native: Option<Box<crate::raw::native::Builder>>,
    bytes: Vec<u8>,
    limits: JsonLimits,
    nodes: usize,
    depth: usize,
    path: String,
    path_omitted: bool,
    first: Option<ValueConversionError>,
}
impl State {
    fn guard(&self) -> Result<(), ValueConversionError> {
        match &self.first {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }
    fn latch(&mut self, error: ValueConversionError) -> ValueConversionError {
        let error = self.locate(error);
        self.first.get_or_insert(error).clone()
    }
    fn locate(&self, mut error: ValueConversionError) -> ValueConversionError {
        if error.pointer.is_none() && !error.path_omitted_for_limit {
            error.pointer = (!self.path_omitted).then(|| self.path.clone());
            error.path_omitted_for_limit = self.path_omitted;
        }
        error
    }
    fn fail(&mut self, kind: ValueConversionErrorKind, message: &str) -> ValueConversionError {
        self.latch(ValueConversionError::new(kind, message))
    }
    fn byte_limit(&mut self) -> ValueConversionError {
        let message = format!(
            "the value's JSON exceeds the byte limit of {} bytes",
            self.limits.max_bytes
        );
        self.fail(ValueConversionErrorKind::Limit, &message)
    }
    fn size(&self) -> usize {
        self.native.as_ref().map_or(self.bytes.len(), |n| n.offset)
    }
    fn write(&mut self, bytes: &[u8]) -> Result<(), ValueConversionError> {
        self.guard()?;
        if bytes.len() > self.limits.max_bytes.saturating_sub(self.size()) {
            return Err(self.byte_limit());
        }
        if let Some(n) = self.native.as_mut() {
            n.token(bytes)
        } else {
            self.bytes.extend_from_slice(bytes);
        }
        Ok(())
    }
    fn node(&mut self) -> Result<(), ValueConversionError> {
        self.guard()?;
        if self.nodes >= self.limits.max_nodes {
            let message = format!(
                "the value exceeds the node limit of {} nodes",
                self.limits.max_nodes
            );
            return Err(self.fail(ValueConversionErrorKind::Limit, &message));
        }
        self.nodes += 1;
        Ok(())
    }
    fn string(&mut self, value: &str) -> Result<(), ValueConversionError> {
        self.guard()?;
        // Encoding never shrinks a string. Refuse an oversized span before
        // scanning it; individual escaped spans still receive exact checks.
        if value.len()
            > self
                .limits
                .max_bytes
                .saturating_sub(self.size())
                .saturating_sub(2)
        {
            return Err(self.byte_limit());
        }
        if let Some(n) = self.native.as_mut() {
            if n.string(value, self.limits.max_bytes) {
                return Ok(());
            } else {
                return Err(self.byte_limit());
            }
        }
        self.write(b"\"")?;
        let bytes = value.as_bytes();
        let mut start = 0;
        // Quote/control bytes are ASCII boundaries, so whole unescaped UTF-8
        // spans can be admitted/copied once without splitting a scalar value.
        for (index, &byte) in bytes.iter().enumerate() {
            if byte >= 0x20 && byte != b'"' && byte != b'\\' {
                continue;
            }
            self.write(&bytes[start..index])?;
            match byte {
                b'"' => self.write(b"\\\"")?,
                b'\\' => self.write(b"\\\\")?,
                byte => {
                    let hex = b"0123456789abcdef";
                    self.write(&[
                        b'\\',
                        b'u',
                        b'0',
                        b'0',
                        hex[(byte >> 4) as usize],
                        hex[(byte & 15) as usize],
                    ])?;
                }
            }
            start = index + 1;
        }
        self.write(&bytes[start..])?;
        self.write(b"\"")
    }
    fn push_path(&mut self, key: &str) -> (usize, bool) {
        let restore = (self.path.len(), self.path_omitted);
        if self.path_omitted {
            return restore;
        }
        let remaining = DIAGNOSTIC_LIMIT
            .saturating_sub(self.path.len())
            .saturating_sub(1);
        if self.path.len() == DIAGNOSTIC_LIMIT || key.len() > remaining {
            self.path_omitted = true;
            return restore;
        }
        let escapes = key.bytes().filter(|b| matches!(b, b'~' | b'/')).count();
        if escapes > remaining - key.len() {
            self.path_omitted = true;
            return restore;
        }
        self.path.push('/');
        if escapes == 0 {
            self.path.push_str(key);
        } else {
            let mut start = 0;
            for (index, byte) in key.bytes().enumerate() {
                let escaped = match byte {
                    b'~' => "~0",
                    b'/' => "~1",
                    _ => continue,
                };
                self.path.push_str(&key[start..index]);
                self.path.push_str(escaped);
                start = index + 1;
            }
            self.path.push_str(&key[start..]);
        }
        restore
    }
    fn restore_path(&mut self, restore: (usize, bool)) {
        self.path.truncate(restore.0);
        self.path_omitted = restore.1;
    }
    fn child<T: Serialize + ?Sized>(
        &mut self,
        key: &str,
        value: &T,
    ) -> Result<(), ValueConversionError> {
        self.guard()?;
        let parent = self.push_path(key);
        let result = value.serialize(&mut *self).map_err(|e| self.locate(e));
        if let Err(e) = &result {
            self.first.get_or_insert_with(|| e.clone());
        }
        self.restore_path(parent);
        result
    }
    /// What remains of each limit for a value written at the current position.
    fn remaining(&self) -> JsonLimits {
        JsonLimits {
            max_bytes: self.limits.max_bytes.saturating_sub(self.size()),
            max_nodes: self.limits.max_nodes.saturating_sub(self.nodes),
            max_depth: self.limits.max_depth.saturating_sub(self.depth),
        }
    }
    /// Admit one complete JSON text from the private RawValue protocol. The
    /// text is untrusted: parse it under the remaining allowance, then copy it.
    fn raw_text(&mut self, text: &str) -> Result<(), ValueConversionError> {
        if self.native.is_some() {
            return Err(self.fail(
                ValueConversionErrorKind::UnsupportedRepresentation,
                "use existing exact-value conversion for RawValue",
            ));
        }
        let parsed = JsonValue::parse_with_limits(text, self.remaining()).map_err(|e| {
            self.fail(
                if e.kind() == crate::InputErrorKind::Limit {
                    ValueConversionErrorKind::Limit
                } else {
                    ValueConversionErrorKind::UnsupportedRepresentation
                },
                crate::json::input_error_description(e.code()).unwrap_or(e.code()),
            )
        })?;
        self.admit_parsed(&parsed, text)
    }
    /// Admit a nested `JsonValue` from its arena. Its text parses to exactly
    /// its own nodes, so when they fit the remaining node and depth allowances
    /// parsing the text again could only reproduce them. When they do not, the
    /// parse decides which limit refuses, as it does for any raw text. The
    /// byte limit is checked against the encoded length before the value is
    /// exported, so a refused value is never exported.
    fn exact(&mut self, value: &JsonValue) -> Result<(), ValueConversionError> {
        if self.native.is_some() {
            return NativeBuilder::append(self, value);
        }
        let remaining = self.remaining();
        if value.encoded_len() > remaining.max_bytes {
            return Err(self.byte_limit());
        }
        let text = value.export_json();
        if crate::backend::node_count(value.view()) <= remaining.max_nodes
            && crate::backend::depth_at_most(value, remaining.max_depth)
        {
            self.admit_parsed(value, &text)
        } else {
            self.raw_text(&text)
        }
    }
    fn admit_parsed(&mut self, parsed: &JsonValue, text: &str) -> Result<(), ValueConversionError> {
        if parsed.has_duplicate_names() {
            return Err(self.fail(
                ValueConversionErrorKind::DuplicateKey,
                "exact JSON contains duplicate members",
            ));
        }
        self.nodes += crate::backend::node_count(parsed.view());
        self.write(text.as_bytes())
    }
    fn begin(&mut self, object: bool) -> Result<(), ValueConversionError> {
        self.node()?;
        if self.depth >= self.limits.max_depth {
            // The depth limit is the caller's or the profile's ceiling, whichever is lower.
            let message = if self.limits.max_depth == SERDE_MAX_DEPTH {
                format!(
                    "the value nests containers more than {SERDE_MAX_DEPTH} levels deep, the most this conversion admits"
                )
            } else {
                format!(
                    "the value nests containers more than {} levels deep, the configured depth limit",
                    self.limits.max_depth
                )
            };
            return Err(self.fail(ValueConversionErrorKind::Limit, &message));
        }
        self.depth += 1;
        self.write(if object { b"{" } else { b"[" })
    }
}
impl JsonValue {
    /// Checked Serde profile: finite numbers (including exact i128/u128), string
    /// map keys, unique members, standard containers/enums, and bytes as arrays.
    /// Pinned `serde_json::Number` tokens preserve their exact spelling.
    /// Nested `JsonValue` and Serde `RawValue` wrappers retain every number token
    /// and string unit. They obey the same limits and unique-member rule.
    /// Limits bound emitted storage, not user serializer work.
    /// This recursive Serde profile has a ceiling of 128 containers, independent
    /// of the larger iterative exact-parser depth limit.
    ///
    /// Under `#[serde(flatten)]` Serde drops an exact value's wrapper. A flattened
    /// `JsonValue`, directly or through a transparent wrapper or `Option`, is
    /// refused as [`ValueConversionErrorKind::UnsupportedRepresentation`] rather
    /// than kept under the private RawValue name. A third-party RawValue such as
    /// `Box<serde_json::value::RawValue>` makes no offer this conversion can
    /// recognize: flattened, it is kept as serde_json emits it, a literal
    /// `$serde_json::private::RawValue` member holding the raw text as a string,
    /// the same as a flattened ordinary map with that key.
    ///
    /// # Errors
    /// Returns a conversion error if serialization fails, a value cannot be represented as JSON (including non-finite numbers or unsupported map keys), or an admission limit is exceeded.
    pub fn from_serializable<T: Serialize + ?Sized>(
        value: &T,
    ) -> Result<Self, ValueConversionError> {
        Self::from_serializable_with_limits(value, JsonLimits::default())
    }
    /// Checked conversion with explicit byte/node/depth bounds. Effective container
    /// depth is `min(limits.max_depth, 128)`; larger requested depths do not lift
    /// the recursive Serde profile ceiling. Exact parsing is unaffected.
    ///
    /// # Errors
    /// Returns a conversion error if serialization fails, a value cannot be represented as JSON (including non-finite numbers or unsupported map keys), or an admission limit is exceeded.
    pub fn from_serializable_with_limits<T: Serialize + ?Sized>(
        value: &T,
        mut limits: JsonLimits,
    ) -> Result<Self, ValueConversionError> {
        limits.max_depth = limits.max_depth.min(SERDE_MAX_DEPTH);
        let _converting = Converting::enter();
        let mut state = State::empty(limits);
        let result = value.serialize(&mut state).map_err(|e| state.locate(e));
        if let Some(error) = state.first {
            return Err(error);
        }
        result?;
        #[cfg(test)]
        crate::probe::bridge();
        let bytes = std::mem::take(&mut state.bytes);
        Self::parse_owned_with_limits(bytes, limits).map_err(|e| {
            state.locate(ValueConversionError::new(
                ValueConversionErrorKind::Serialization,
                crate::json::input_error_description(e.code).unwrap_or(e.code),
            ))
        })
    }
}
struct Compound<'a> {
    state: &'a mut State,
    object: bool,
    number_token: bool,
    raw_token: bool,
    index: usize,
    key: Option<Cow<'static, str>>,
    seen: BTreeSet<Cow<'static, str>>,
    variant_parent: Option<(usize, bool)>,
}
impl Compound<'_> {
    fn prefix(&mut self) -> Result<(), ValueConversionError> {
        self.state.guard()?;
        if self.index > 0 {
            self.state.write(b",")?;
        }
        Ok(())
    }
    fn element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), ValueConversionError> {
        self.prefix()?;
        let mut index = itoa::Buffer::new();
        self.state.child(index.format(self.index), value)?;
        self.index += 1;
        Ok(())
    }
    fn key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), ValueConversionError> {
        self.state.guard()?;
        if self.key.is_some() {
            return Err(self
                .state
                .fail(ValueConversionErrorKind::Serialization, "map value missing"));
        }
        let key = key
            .serialize(KeySerializer {
                string_only: false,
                limit: self
                    .state
                    .limits
                    .max_bytes
                    .saturating_sub(self.state.size()),
            })
            .map_err(|e| {
                let e = self.state.locate(e);
                self.state.first.get_or_insert_with(|| e.clone());
                e
            })?;
        // The private name as a map key while this conversion's own offer is
        // pending is an exact value whose wrapper a serializer dropped; its
        // text would otherwise be kept as a string under that name.
        if key == RAW_TOKEN && offer_pending() {
            return Err(self.state.fail(
                ValueConversionErrorKind::UnsupportedRepresentation,
                "an exact JSON value lost its wrapper, as with #[serde(flatten)], and cannot be spliced",
            ));
        }
        self.admit_key(Cow::Owned(key))
    }
    // Serde supplies struct field names with a static lifetime. Borrow those
    // names while keeping dynamically serialized map keys owned.
    fn admit_key(&mut self, key: Cow<'static, str>) -> Result<(), ValueConversionError> {
        self.state.guard()?;
        if self.key.is_some() {
            return Err(self
                .state
                .fail(ValueConversionErrorKind::Serialization, "map value missing"));
        }
        if key.len()
            > self
                .state
                .limits
                .max_bytes
                .saturating_sub(self.state.size())
        {
            return Err(self.state.fail(
                ValueConversionErrorKind::Limit,
                "map key exceeds byte limit",
            ));
        }
        if self.seen.contains(&key) {
            let parent = self.state.push_path(&key);
            let e = self.state.fail(
                ValueConversionErrorKind::DuplicateKey,
                "duplicate emitted member",
            );
            self.state.restore_path(parent);
            return Err(e);
        }
        self.prefix()?;
        self.state.node()?;
        self.state.string(&key)?;
        self.state.write(b":")?;
        self.key = Some(key);
        Ok(())
    }
    fn value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), ValueConversionError> {
        self.state.guard()?;
        let key = self.key.take().ok_or_else(|| {
            self.state
                .fail(ValueConversionErrorKind::Serialization, "map key missing")
        })?;
        self.state.child(&key, value)?;
        self.seen.insert(key);
        self.index += 1;
        Ok(())
    }
    fn number<T: Serialize + ?Sized>(
        &mut self,
        key: &str,
        value: &T,
    ) -> Result<(), ValueConversionError> {
        self.state.guard()?;
        if key != NUMBER_TOKEN || self.index != 0 {
            return Err(self.state.fail(
                ValueConversionErrorKind::UnsupportedRepresentation,
                "invalid Number serialization protocol",
            ));
        }
        let remaining = self
            .state
            .limits
            .max_bytes
            .saturating_sub(self.state.size());
        let token = value
            .serialize(KeySerializer {
                limit: remaining,
                string_only: true,
            })
            .map_err(|e| {
                if e.kind() == ValueConversionErrorKind::NonStringKey {
                    self.state.fail(
                        ValueConversionErrorKind::UnsupportedRepresentation,
                        "Number protocol requires a string token",
                    )
                } else {
                    self.state.latch(e)
                }
            })?;
        // Validate in isolation: a forged token cannot inject another value or a
        // private protocol path. Preserve the caller's current emitted location.
        let number = JsonValue::parse_with_limits(
            &token,
            JsonLimits {
                max_bytes: remaining,
                max_nodes: 1,
                max_depth: 0,
            },
        )
        .map_err(|_| {
            self.state.fail(
                ValueConversionErrorKind::UnsupportedRepresentation,
                "Number protocol requires one complete JSON number",
            )
        })?;
        if number.kind() != JsonKind::Number || number.text() != token {
            return Err(self.state.fail(
                ValueConversionErrorKind::UnsupportedRepresentation,
                "Number protocol requires one complete JSON number",
            ));
        }
        self.state.write(token.as_bytes())?;
        self.index = 1;
        Ok(())
    }
    fn raw<T: Serialize + ?Sized>(
        &mut self,
        key: &str,
        value: &T,
    ) -> Result<(), ValueConversionError> {
        self.state.guard()?;
        if key != RAW_TOKEN || self.index != 0 {
            return Err(self.state.fail(
                ValueConversionErrorKind::UnsupportedRepresentation,
                "invalid RawValue serialization protocol",
            ));
        }
        let text = value
            .serialize(KeySerializer {
                limit: self.state.remaining().max_bytes,
                string_only: true,
            })
            .map_err(|e| match e.kind() {
                ValueConversionErrorKind::NonStringKey => self.state.fail(
                    ValueConversionErrorKind::UnsupportedRepresentation,
                    "RawValue protocol requires a string token",
                ),
                ValueConversionErrorKind::Limit => self.state.byte_limit(),
                _ => self.state.latch(e),
            })?;
        self.state.raw_text(&text)?;
        self.index = 1;
        Ok(())
    }
    fn finish(self) -> Result<(), ValueConversionError> {
        self.state.guard()?;
        if self.number_token || self.raw_token {
            return if self.index == 1 {
                Ok(())
            } else {
                Err(self.state.fail(
                    ValueConversionErrorKind::UnsupportedRepresentation,
                    "JSON token protocol value missing",
                ))
            };
        }
        if self.key.is_some() {
            return Err(self
                .state
                .fail(ValueConversionErrorKind::Serialization, "map value missing"));
        }
        self.state.write(if self.object { b"}" } else { b"]" })?;
        self.state.depth -= 1;
        if let Some(parent) = self.variant_parent {
            self.state.write(b"}")?;
            self.state.depth -= 1;
            self.state.restore_path(parent);
        }
        Ok(())
    }
}
fn compound(state: &mut State, object: bool) -> Result<Compound<'_>, ValueConversionError> {
    state.begin(object)?;
    Ok(Compound {
        state,
        object,
        number_token: false,
        raw_token: false,
        index: 0,
        key: None,
        seen: BTreeSet::new(),
        variant_parent: None,
    })
}
// The already-pinned JSON integer formatter uses bounded stack storage for all
// primitive integer widths; it also avoids general Display machinery for paths.
macro_rules! integer { ($($name:ident:$ty:ty),*)=>{$(fn $name(self,v:$ty)->Result<(),Self::Error>{self.node()?;
        if let Some(n)=self.native.as_mut(){
            let negative=<$ty>::MIN != 0 && (v as i128)<0;
            let mag=if negative{(v as u128).wrapping_neg()}else{v as u128};
            if n.integer(negative,mag,self.limits.max_bytes){return Ok(())}else{return Err(self.byte_limit())}
        }
        let mut buffer=itoa::Buffer::new();self.write(buffer.format(v).as_bytes())})*}; }
impl<'a> Serializer for &'a mut State {
    type Ok = ();
    type Error = ValueConversionError;
    type SerializeSeq = Compound<'a>;
    type SerializeTuple = Compound<'a>;
    type SerializeTupleStruct = Compound<'a>;
    type SerializeTupleVariant = Compound<'a>;
    type SerializeMap = Compound<'a>;
    type SerializeStruct = Compound<'a>;
    type SerializeStructVariant = Compound<'a>;
    integer!(serialize_i8:i8,serialize_i16:i16,serialize_i32:i32,serialize_i64:i64,serialize_i128:i128,serialize_u8:u8,serialize_u16:u16,serialize_u32:u32,serialize_u64:u64,serialize_u128:u128);
    fn serialize_bool(self, v: bool) -> Result<(), Self::Error> {
        self.node()?;
        self.write(if v { b"true" } else { b"false" })
    }
    fn serialize_f32(self, v: f32) -> Result<(), Self::Error> {
        if !v.is_finite() {
            return Err(self.fail(
                ValueConversionErrorKind::NonFiniteNumber,
                "non-finite number",
            ));
        }
        self.node()?;
        self.write(zmij::Buffer::new().format_finite(v).as_bytes())
    }
    fn serialize_f64(self, v: f64) -> Result<(), Self::Error> {
        if !v.is_finite() {
            return Err(self.fail(
                ValueConversionErrorKind::NonFiniteNumber,
                "non-finite number",
            ));
        }
        self.node()?;
        self.write(zmij::Buffer::new().format_finite(v).as_bytes())
    }
    fn serialize_char(self, v: char) -> Result<(), Self::Error> {
        self.serialize_str(v.encode_utf8(&mut [0; 4]))
    }
    fn serialize_str(self, v: &str) -> Result<(), Self::Error> {
        self.node()?;
        self.string(v)
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<(), Self::Error> {
        if self.native.is_some() {
            self.node()?;
            if !self
                .native
                .as_mut()
                .unwrap()
                .bytes(v, self.limits.max_bytes)
            {
                return Err(self.byte_limit());
            }
            return Ok(());
        }
        let mut seq = self.serialize_seq(Some(v.len()))?;
        for n in v {
            seq.serialize_element(n)?;
        }
        SerializeSeq::end(seq)
    }
    fn serialize_none(self) -> Result<(), Self::Error> {
        self.serialize_unit()
    }
    fn serialize_some<T: Serialize + ?Sized>(self, v: &T) -> Result<(), Self::Error> {
        self.guard()?;
        v.serialize(self)
    }
    fn serialize_unit(self) -> Result<(), Self::Error> {
        self.node()?;
        self.write(b"null")
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<(), Self::Error> {
        self.serialize_unit()
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        v: &'static str,
    ) -> Result<(), Self::Error> {
        self.serialize_str(v)
    }
    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        v: &T,
    ) -> Result<(), Self::Error> {
        self.guard()?;
        if name == EXACT_TOKEN
            && let Some(value) = take_offer(v)
        {
            return self.exact(&value);
        }
        v.serialize(self)
    }
    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        k: &'static str,
        v: &T,
    ) -> Result<(), Self::Error> {
        let mut map = self.serialize_map(Some(1))?;
        map.admit_key(Cow::Borrowed(k))?;
        map.value(v)?;
        SerializeMap::end(map)
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
        compound(self, false)
    }
    fn serialize_tuple(self, n: usize) -> Result<Self::SerializeTuple, Self::Error> {
        self.serialize_seq(Some(n))
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        n: usize,
    ) -> Result<Self::SerializeTupleStruct, Self::Error> {
        self.serialize_seq(Some(n))
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
        compound(self, true)
    }
    fn serialize_struct(
        self,
        name: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, Self::Error> {
        if name == NUMBER_TOKEN || name == RAW_TOKEN {
            // Number is a single node; RawValue accounts for its parsed subtree.
            if name == NUMBER_TOKEN {
                self.node()?;
            }
            return Ok(Compound {
                state: self,
                object: false,
                number_token: name == NUMBER_TOKEN,
                raw_token: name == RAW_TOKEN,
                index: 0,
                key: None,
                seen: BTreeSet::new(),
                variant_parent: None,
            });
        }
        if name.starts_with("$serde_json::private::") {
            return Err(self.fail(
                ValueConversionErrorKind::UnsupportedRepresentation,
                "unsupported private serde_json serialization protocol",
            ));
        }
        self.serialize_map(None)
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        k: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, Self::Error> {
        variant(self, k, false)
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        k: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, Self::Error> {
        variant(self, k, true)
    }
    fn collect_str<T: fmt::Display + ?Sized>(self, v: &T) -> Result<(), Self::Error> {
        self.guard()?;
        let text = capture(v, self.limits.max_bytes.saturating_sub(self.size()))
            .map_err(|e| self.latch(e))?;
        self.serialize_str(&text)
    }
}
fn variant<'a>(
    state: &'a mut State,
    key: &str,
    object: bool,
) -> Result<Compound<'a>, ValueConversionError> {
    state.begin(true)?;
    state.node()?;
    state.string(key)?;
    state.write(b":")?;
    let parent = state.push_path(key);
    let mut c = compound(state, object)?;
    c.variant_parent = Some(parent);
    Ok(c)
}
macro_rules! sequence_impl {
    ($trait:path, $method:ident) => {
        impl $trait for Compound<'_> {
            type Ok = ();
            type Error = ValueConversionError;
            fn $method<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), Self::Error> {
                self.element(v)
            }
            fn end(self) -> Result<(), Self::Error> {
                self.finish()
            }
        }
    };
}
sequence_impl!(SerializeSeq, serialize_element);
sequence_impl!(ser::SerializeTuple, serialize_element);
sequence_impl!(ser::SerializeTupleStruct, serialize_field);
sequence_impl!(ser::SerializeTupleVariant, serialize_field);
impl SerializeMap for Compound<'_> {
    type Ok = ();
    type Error = ValueConversionError;
    fn serialize_key<T: Serialize + ?Sized>(&mut self, k: &T) -> Result<(), Self::Error> {
        self.key(k)
    }
    fn serialize_value<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), Self::Error> {
        self.value(v)
    }
    fn end(self) -> Result<(), Self::Error> {
        self.finish()
    }
}
impl ser::SerializeStruct for Compound<'_> {
    type Ok = ();
    type Error = ValueConversionError;
    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        k: &'static str,
        v: &T,
    ) -> Result<(), Self::Error> {
        if self.raw_token {
            self.raw(k, v)
        } else if self.number_token {
            self.number(k, v)
        } else {
            self.admit_key(Cow::Borrowed(k))?;
            self.value(v)
        }
    }
    fn end(self) -> Result<(), Self::Error> {
        self.finish()
    }
}
impl ser::SerializeStructVariant for Compound<'_> {
    type Ok = ();
    type Error = ValueConversionError;
    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        k: &'static str,
        v: &T,
    ) -> Result<(), Self::Error> {
        self.admit_key(Cow::Borrowed(k))?;
        self.value(v)
    }
    fn end(self) -> Result<(), Self::Error> {
        self.finish()
    }
}
struct KeySerializer {
    limit: usize,
    string_only: bool,
}
fn key_error() -> ValueConversionError {
    ValueConversionError::new(
        ValueConversionErrorKind::NonStringKey,
        "map keys must serialize as strings",
    )
}
macro_rules! invalid_keys {($($name:ident:$ty:ty),*)=>{$(fn $name(self,_:$ty)->Result<Self::Ok,Self::Error>{Err(key_error())})*};}
impl Serializer for KeySerializer {
    type Ok = String;
    type Error = ValueConversionError;
    type SerializeSeq = ser::Impossible<String, ValueConversionError>;
    type SerializeTuple = Self::SerializeSeq;
    type SerializeTupleStruct = Self::SerializeSeq;
    type SerializeTupleVariant = Self::SerializeSeq;
    type SerializeMap = Self::SerializeSeq;
    type SerializeStruct = Self::SerializeSeq;
    type SerializeStructVariant = Self::SerializeSeq;
    invalid_keys!(serialize_bool:bool,serialize_i8:i8,serialize_i16:i16,serialize_i32:i32,serialize_i64:i64,serialize_i128:i128,serialize_u8:u8,serialize_u16:u16,serialize_u32:u32,serialize_u64:u64,serialize_u128:u128,serialize_f32:f32,serialize_f64:f64,serialize_bytes:&[u8]);
    fn serialize_str(self, v: &str) -> Result<String, Self::Error> {
        if v.len() > self.limit {
            return Err(ValueConversionError::new(
                ValueConversionErrorKind::Limit,
                "map key exceeds byte limit",
            ));
        }
        Ok(v.into())
    }
    fn serialize_char(self, v: char) -> Result<String, Self::Error> {
        if self.string_only {
            return Err(key_error());
        }
        self.serialize_str(v.encode_utf8(&mut [0; 4]))
    }
    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        v: &T,
    ) -> Result<String, Self::Error> {
        if self.string_only {
            return Err(key_error());
        }
        v.serialize(self)
    }
    fn serialize_none(self) -> Result<String, Self::Error> {
        Err(key_error())
    }
    fn serialize_some<T: Serialize + ?Sized>(self, _: &T) -> Result<String, Self::Error> {
        Err(key_error())
    }
    fn serialize_unit(self) -> Result<String, Self::Error> {
        Err(key_error())
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<String, Self::Error> {
        Err(key_error())
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
    ) -> Result<String, Self::Error> {
        Err(key_error())
    }
    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<String, Self::Error> {
        Err(key_error())
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
        Err(key_error())
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Self::Error> {
        Err(key_error())
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, Self::Error> {
        Err(key_error())
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, Self::Error> {
        Err(key_error())
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
        Err(key_error())
    }
    fn serialize_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, Self::Error> {
        Err(key_error())
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, Self::Error> {
        Err(key_error())
    }
    fn collect_str<T: fmt::Display + ?Sized>(self, v: &T) -> Result<String, Self::Error> {
        if self.string_only {
            return Err(key_error());
        }
        capture(v, self.limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refused_map_never_accumulates_new_keys_or_output() {
        let mut state = State {
            native: None,
            bytes: Vec::new(),
            limits: JsonLimits {
                max_bytes: 2,
                ..Default::default()
            },
            nodes: 0,
            depth: 0,
            path: String::new(),
            path_omitted: false,
            first: None,
        };
        let mut map = compound(&mut state, true).unwrap();
        assert!(map.key("first").is_err());
        for n in 0..10000 {
            assert!(map.key(&n.to_string()).is_err());
            assert!(map.admit_key(Cow::Borrowed("static-field")).is_err());
        }
    }
    // Runs `scenario` against a conversion state while a checked conversion
    // is marked as running, which is when values are offered.
    fn inside(
        scenario: impl Fn(&mut State) -> Result<(), ValueConversionError>,
    ) -> Result<JsonValue, ValueConversionError> {
        let _converting = Converting::enter();
        let mut state = State {
            native: None,
            bytes: Vec::new(),
            limits: JsonLimits {
                max_depth: SERDE_MAX_DEPTH,
                ..JsonLimits::default()
            },
            nodes: 0,
            depth: 0,
            path: String::new(),
            path_omitted: false,
            first: None,
        };
        scenario(&mut state)?;
        JsonValue::parse_owned_with_limits(state.bytes, JsonLimits::default())
            .map_err(|_| ValueConversionError::new(ValueConversionErrorKind::Limit, "parse"))
    }
    #[test]
    fn an_offer_is_taken_only_for_the_payload_it_was_made_with() {
        // Another exact payload at another address holds repeated members; it
        // must be checked for what it holds, not admitted as the offered value.
        let offered = JsonValue::parse(r#"{"offered":true}"#).unwrap();
        let repeated = JsonValue::parse(r#"{"a":1,"a":2}"#).unwrap();
        let error = inside(|state| {
            let payload = ExactText(&offered);
            let _offer = Offer::new(&offered, &payload);
            let other = ExactText(&repeated);
            state.serialize_newtype_struct(EXACT_TOKEN, &other)
        })
        .unwrap_err();
        assert_eq!(error.kind(), ValueConversionErrorKind::DuplicateKey);
    }
    #[test]
    fn an_offer_is_not_taken_for_another_type_at_the_payload_address() {
        // A wrapper whose first field is the payload shares its address but
        // serializes as itself, as a serializer adapter's transformation would.
        #[repr(C)]
        struct Adapter<'a> {
            payload: ExactText<'a>,
            adapted: &'static str,
        }
        impl Serialize for Adapter<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.adapted)
            }
        }
        let offered = JsonValue::parse(r#"{"offered":true}"#).unwrap();
        let value = inside(|state| {
            let adapter = Adapter {
                payload: ExactText(&offered),
                adapted: "adapted",
            };
            let _offer = Offer::new(&offered, &adapter.payload);
            state.serialize_newtype_struct(EXACT_TOKEN, &adapter)
        })
        .unwrap();
        assert_eq!(value.text(), r#""adapted""#);
    }
    #[test]
    fn exact_values_serialize_and_convert_while_their_thread_exits() {
        // A thread-local registered before the SDK's own is torn down after
        // them; its destructor still serializes and converts exact values.
        use std::{cell::RefCell, collections::BTreeMap, sync::mpsc};
        struct AtExit {
            value: JsonValue,
            report: mpsc::Sender<(String, String)>,
        }
        impl Drop for AtExit {
            fn drop(&mut self) {
                let text = serde_json::to_string(&self.value).unwrap_or_default();
                let converted =
                    JsonValue::from_serializable(&BTreeMap::from([("v", self.value.clone())]))
                        .map(|v| v.text().into_owned())
                        .unwrap_or_default();
                let _ = self.report.send((text, converted));
            }
        }
        thread_local! {
            static AT_EXIT: RefCell<Option<AtExit>> = const { RefCell::new(None) };
        }
        let value = JsonValue::parse("[1]").unwrap();
        let (report, reports) = mpsc::channel();
        std::thread::spawn(move || {
            AT_EXIT.with(|slot| {
                *slot.borrow_mut() = Some(AtExit {
                    value: value.clone(),
                    report,
                });
            });
            assert_eq!(serde_json::to_string(&value).unwrap(), "[1]");
            let nested = JsonValue::from_serializable(&vec![value]).unwrap();
            assert_eq!(nested.text(), "[[1]]");
        })
        .join()
        .unwrap();
        assert_eq!(
            reports.recv().unwrap(),
            ("[1]".to_owned(), r#"{"v":[1]}"#.to_owned())
        );
    }
    #[derive(serde::Serialize)]
    struct Flat<E> {
        id: u32,
        #[serde(flatten)]
        extra: E,
    }
    #[derive(serde::Serialize)]
    #[serde(transparent)]
    struct Transparent(JsonValue);
    fn both<T: Serialize + ?Sized>(value: &T) -> [Result<JsonValue, ValueConversionError>; 2] {
        [
            JsonValue::from_serializable(value),
            JsonValue::from_native(value),
        ]
    }
    fn same(value: &JsonValue, expected: &str) -> bool {
        value.semantic_eq(&JsonValue::parse(expected).unwrap()) == Some(true)
    }
    #[test]
    fn a_flattened_exact_value_is_refused_rather_than_kept_under_the_private_name() {
        use std::collections::BTreeMap;
        // Every subcase and route is checked before asserting. A failure
        // reports where its error came from: an SDK message, or text a
        // serializer supplied through `ser::Error::custom`, which is always
        // `Serialization`. It also isolates the two serde_json steps on this
        // path: ExactText's reparse of the export, and what serde_json itself
        // emits for the same flattened value outside a checked conversion.
        fn check<T: Serialize>(
            failures: &mut Vec<String>,
            case: &str,
            value: &T,
            exact: &JsonValue,
            pointer: &str,
        ) {
            for (route, result) in ["from_serializable", "from_native"]
                .into_iter()
                .zip(both(value))
            {
                let observed = match result {
                    Err(e)
                        if e.kind() == ValueConversionErrorKind::UnsupportedRepresentation
                            && e.pointer() == Some(pointer) =>
                    {
                        continue;
                    }
                    Err(e) => format!(
                        "{:?} at {:?} (path omitted: {}), {} message {:?} (truncated: {})",
                        e.kind(),
                        e.pointer(),
                        e.path_omitted_for_limit(),
                        if e.own_message { "SDK" } else { "serializer" },
                        e.message(),
                        e.message_truncated(),
                    ),
                    Ok(v) => format!("accepted as {}", v.text()),
                };
                let export = exact.export_json();
                let reparse = serde_json::from_str::<&serde_json::value::RawValue>(&export)
                    .err()
                    .map(|e| e.to_string());
                let emitted = serde_json::to_string(value).map_err(|e| e.to_string());
                failures.push(format!(
                    "{case} via {route}: {observed}, expected UnsupportedRepresentation at {pointer:?}; \
                     ExactText reparse error: {reparse:?}; serde_json emits: {emitted:?}"
                ));
            }
        }
        let object = JsonValue::parse(r#"{"a":1}"#).unwrap();
        let literal = JsonValue::parse(format!(r#"{{"{RAW_TOKEN}":"[1]"}}"#)).unwrap();
        let array = JsonValue::parse("[1,2]").unwrap();
        let mut failures = Vec::new();
        let f = &mut failures;
        check(
            f,
            "object",
            &Flat {
                id: 1,
                extra: object.clone(),
            },
            &object,
            "",
        );
        let transparent = Flat {
            id: 1,
            extra: Transparent(object.clone()),
        };
        check(f, "transparent object", &transparent, &object, "");
        check(
            f,
            "Some(object)",
            &Flat {
                id: 1,
                extra: Some(object.clone()),
            },
            &object,
            "",
        );
        check(
            f,
            "literal private member",
            &Flat {
                id: 1,
                extra: literal.clone(),
            },
            &literal,
            "",
        );
        check(
            f,
            "array",
            &Flat {
                id: 1,
                extra: array.clone(),
            },
            &array,
            "",
        );
        let nested = vec![BTreeMap::from([(
            "k",
            Flat {
                id: 1,
                extra: object.clone(),
            },
        )])];
        check(f, "nested in map in sequence", &nested, &object, "/0/k");
        assert!(
            failures.is_empty(),
            "{} failing subcase(s):\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
    #[test]
    fn the_private_name_stays_a_literal_member_without_a_pending_offer() {
        use std::collections::BTreeMap;
        // serde_json never takes the offer this value makes; it is withdrawn
        // before the key that follows.
        struct ViaSerdeJson(JsonValue);
        impl Serialize for ViaSerdeJson {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let text = serde_json::to_string(&self.0).map_err(ser::Error::custom)?;
                let mut map = s.serialize_map(Some(1))?;
                map.serialize_entry(RAW_TOKEN, &text)?;
                map.end()
            }
        }
        let flattened = Flat {
            id: 1,
            extra: BTreeMap::from([
                (RAW_TOKEN, JsonValue::parse(r#""[1]""#).unwrap()),
                ("a", JsonValue::parse("[1]").unwrap()),
            ]),
        };
        for result in both(&flattened) {
            assert!(same(
                &result.unwrap(),
                &format!(r#"{{"id":1,"{RAW_TOKEN}":"[1]","a":[1]}}"#)
            ));
        }
        for result in both(&ViaSerdeJson(JsonValue::parse("[1]").unwrap())) {
            assert!(same(
                &result.unwrap(),
                &format!(r#"{{"{RAW_TOKEN}":"[1]"}}"#)
            ));
        }
    }
    #[test]
    fn a_payload_whose_offer_is_not_taken_is_written_as_serde_json_writes_raw_values() {
        // serde_json inside a conversion does not take the offer. It still
        // copies the export verbatim, including a member spelling the private
        // name, and writes what serde_json's own RawValue writes.
        let object = JsonValue::parse(r#"{"a":[1,2.50]}"#).unwrap();
        let literal = JsonValue::parse(format!(r#"{{"{RAW_TOKEN}":"[1]"}}"#)).unwrap();
        let raw = serde_json::value::RawValue::from_string(object.export_json().into_owned());
        let outside = serde_json::to_string(&raw.unwrap()).unwrap();
        let _converting = Converting::enter();
        for value in [&object, &literal] {
            assert_eq!(serde_json::to_string(value).unwrap(), value.export_json());
        }
        assert_eq!(serde_json::to_string(&object).unwrap(), outside);
    }
    #[test]
    fn an_enclosing_conversions_pending_offer_does_not_refuse_a_nested_conversion() {
        use std::collections::BTreeMap;
        let offered = JsonValue::parse(r#"{"offered":true}"#).unwrap();
        let _converting = Converting::enter();
        let payload = ExactText(&offered);
        let _offer = Offer::new(&offered, &payload);
        assert!(offer_pending());
        for result in both(&BTreeMap::from([(RAW_TOKEN, "[1]")])) {
            assert!(same(
                &result.unwrap(),
                &format!(r#"{{"{RAW_TOKEN}":"[1]"}}"#)
            ));
        }
        assert!(offer_pending());
    }
    #[test]
    fn exact_embeds_and_duplicate_refusals_are_unchanged() {
        use std::collections::BTreeMap;
        let literal = format!(r#"{{"{RAW_TOKEN}":"[1]"}}"#);
        let embedded = BTreeMap::from([("k", JsonValue::parse(&literal).unwrap())]);
        for result in both(&embedded) {
            assert!(same(&result.unwrap(), &format!(r#"{{"k":{literal}}}"#)));
        }
        let repeated = BTreeMap::from([("k", JsonValue::parse(r#"{"a":1,"a":2}"#).unwrap())]);
        for result in both(&repeated) {
            assert_eq!(
                result.unwrap_err().kind(),
                ValueConversionErrorKind::DuplicateKey
            );
        }
        let sibling = Flat {
            id: 1,
            extra: BTreeMap::from([("id", 2)]),
        };
        for result in both(&sibling) {
            assert_eq!(
                result.unwrap_err().kind(),
                ValueConversionErrorKind::DuplicateKey
            );
        }
    }
}

impl JsonValue {
    /// Experimental opt-in conversion. In this profile, serialize_bytes explicitly
    /// requests a Base64 string. Standard `Vec<u8>` serializes as a JSON array.
    ///
    /// Flattening follows [`from_serializable`](Self::from_serializable): a
    /// flattened `JsonValue` is refused, while a flattened third-party RawValue
    /// is the literal `$serde_json::private::RawValue` member serde_json emits.
    pub fn from_native<T: Serialize + ?Sized>(value: &T) -> Result<Self, ValueConversionError> {
        Self::from_native_with_limits(value, JsonLimits::default())
    }
    /// Checked capture into an owned value with a virtual compact source.
    pub fn from_native_with_limits<T: Serialize + ?Sized>(
        value: &T,
        limits: JsonLimits,
    ) -> Result<Self, ValueConversionError> {
        let _converting = Converting::enter();
        let mut state = State::native(limits);
        let result = value.serialize(&mut state).map_err(|e| state.locate(e));
        if let Some(error) = state.first {
            return Err(error);
        }
        result?;
        state.finish_native()
    }
}

mod builder;
pub use builder::NativeBuilder;

impl State {
    fn native(mut limits: JsonLimits) -> Self {
        limits.max_depth = limits.max_depth.min(SERDE_MAX_DEPTH);
        Self::native_events(limits)
    }
    fn native_events(mut limits: JsonLimits) -> Self {
        #[cfg(test)]
        crate::probe::capture();
        limits.max_depth = limits.max_depth.min(JsonLimits::default().max_depth);
        limits.max_nodes = limits.max_nodes.min(u32::MAX as usize);
        Self {
            native: Some(Box::new(crate::raw::native::Builder::new())),
            ..Self::empty(limits)
        }
    }
    fn empty(limits: JsonLimits) -> Self {
        Self {
            native: None,
            bytes: Vec::new(),
            limits,
            nodes: 0,
            depth: 0,
            path: String::new(),
            path_omitted: false,
            first: None,
        }
    }
    fn finish_native(mut self) -> Result<JsonValue, ValueConversionError> {
        self.guard()?;
        self.native
            .take()
            .unwrap()
            .finish(self.nodes)
            .ok_or_else(|| self.fail(ValueConversionErrorKind::Serialization, "malformed value"))
    }
}
