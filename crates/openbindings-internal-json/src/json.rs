//! Exact JSON values and source-backed views.
use crate::Pointer;
use crate::decimal::Decimal;
use crate::raw::{Arena, Id, Kind, Limits, Problem};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{borrow::Cow, collections::BTreeMap, fmt, sync::Arc};

/// Finite input limits. Nesting counts arrays and objects, including the root.
/// Start from `Default` and set the fields to change; later versions may add limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct JsonLimits {
    /// Maximum admitted source bytes; default 32 MiB (33,554,432 bytes).
    pub max_bytes: usize,
    /// Maximum nested arrays/objects, including a container root; default 10,000.
    pub max_depth: usize,
    /// Maximum parsed nodes, including object-name string tokens; default 1,000,000. The internal index also caps this at `u32::MAX`.
    pub max_nodes: usize,
}
impl Default for JsonLimits {
    fn default() -> Self {
        Self {
            max_bytes: 32 * 1024 * 1024,
            max_depth: crate::depth::DEFAULT_MAX_DEPTH,
            max_nodes: 1_000_000,
        }
    }
}
/// Why an exact input could not be represented. Later versions may add kinds,
/// so a `match` needs a fallback arm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum InputErrorKind {
    /// Input bytes are not valid UTF-8.
    InvalidUtf8,
    /// A leading UTF-8 byte order mark is not admitted.
    ByteOrderMark,
    /// The input does not satisfy JSON grammar.
    Syntax,
    /// An input byte, nesting or node limit was reached.
    /// The detailed code selects the setting: `byte-limit` uses
    /// [`JsonLimits::max_bytes`], `depth-limit` uses [`JsonLimits::max_depth`],
    /// and `node-limit` uses [`JsonLimits::max_nodes`].
    Limit,
}

#[derive(Clone)]
/// Exact JSON admission failure. It is separate from document conformance and schema-instance outcomes.
/// `Display` writes what the parser expected or found and the byte where, such as
/// `expected a colon after the member name at byte 5`. Use [`Self::code`] and
/// [`Self::byte_offset`] for programmatic handling. Equality compares the kind,
/// byte offset and code.
pub struct InputError {
    pub(crate) kind: InputErrorKind,
    pub(crate) byte_offset: usize,
    pub(crate) line: usize,
    pub(crate) byte_column: usize,
    pub(crate) code: &'static str,
}
impl InputError {
    /// Broad admission failure category.
    pub fn kind(&self) -> InputErrorKind {
        self.kind
    }
    /// Zero-based original-input byte offset; an end-of-input failure may equal the input length.
    pub fn byte_offset(&self) -> usize {
        self.byte_offset
    }
    /// One-based original source line, counted once on failure. A refusal of a
    /// value that has no source text reports 1.
    pub fn line(&self) -> usize {
        self.line
    }
    /// One-based UTF-8 byte column, not a character or UTF-16 column. A refusal
    /// of a value that has no source text reports 1.
    pub fn byte_column(&self) -> usize {
        self.byte_column
    }
    /// Stable detailed parse/admission code, suitable for branching.
    pub fn code(&self) -> &'static str {
        self.code
    }
}
impl PartialEq for InputError {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind && self.byte_offset == other.byte_offset && self.code == other.code
    }
}
impl Eq for InputError {}
impl std::fmt::Debug for InputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Only fixed parser/admission reasons are safe; `backend::input_error`
        // accepts any code.
        let code = match self.code {
            "bom"
            | "byte-limit"
            | "colon"
            | "comma-or-close"
            | "depth-limit"
            | "escape"
            | "exponent"
            | "fraction"
            | "literal"
            | "node-limit"
            | "number"
            | "object-key"
            | "string-control"
            | "trailing-token"
            | "unicode-escape"
            | "unterminated-string"
            | "utf8"
            | "value" => self.code,
            _ => "<redacted>",
        };
        f.debug_struct("InputError")
            .field("code", &code)
            .field("kind", &self.kind)
            .field("byte_offset", &self.byte_offset)
            .finish_non_exhaustive()
    }
}
/// What a parser or admission code reports, as a fixed phrase; `None` for a
/// code the parser and admission never emit.
pub(crate) fn input_error_description(code: &str) -> Option<&'static str> {
    Some(match code {
        "bom" => "JSON text must not begin with a byte-order mark",
        "utf8" => "JSON text must use valid UTF-8",
        "comma-or-close" => "expected a comma or the end of the container",
        "object-key" => "expected a quoted object member name",
        "colon" => "expected a colon after the member name",
        "trailing-token" => "unexpected content after the JSON value",
        "number" => "invalid JSON number",
        "fraction" => "expected a digit after the decimal point",
        "exponent" => "expected a digit in the number exponent",
        "value" => "expected a JSON value",
        "literal" => "expected true, false or null",
        "unterminated-string" => "expected the closing quote of the string",
        "string-control" => "control characters in strings must be escaped",
        "escape" => "invalid JSON string escape",
        "unicode-escape" => "expected four hexadecimal digits in the Unicode escape",
        "byte-limit" => "the input exceeds the admitted byte limit",
        "depth-limit" => "the input nests deeper than the admitted depth limit",
        "node-limit" => "the input holds more nodes than the admitted node limit",
        _ => return None,
    })
}
impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let description = input_error_description(self.code).unwrap_or(self.code);
        write!(f, "{description} at byte {}", self.byte_offset)
    }
}
impl std::error::Error for InputError {}

/// A prefix needs more bytes, or its first value cannot be admitted.
/// Diagnostics never include supplied input. Later versions may add variants.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum JsonPrefixError {
    /// The buffer can still become valid, but the value's boundary is unknown.
    /// Retain the buffer; choose retries to suit the producer, as described in
    /// [`JsonValue::parse_prefix_with_limits`]. At known EOF, pass the remainder
    /// to [`JsonValue::parse_with_limits`].
    Incomplete,
    /// Invalid encoding, JSON syntax or an exceeded admission limit.
    Invalid(InputError),
}
impl fmt::Display for JsonPrefixError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Incomplete => f.write_str("the buffer ends before the JSON value is complete"),
            Self::Invalid(error) => error.fmt(f),
        }
    }
}
impl std::error::Error for JsonPrefixError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Incomplete => None,
            Self::Invalid(error) => Some(error),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Exact JSON token category, without coercion or interpretation.
///
/// JSON has exactly these six kinds, so this closed partition may be
/// exhaustively matched:
/// ```
/// # use openbindings_internal_json as openbindings;
/// use openbindings::JsonKind;
/// fn container(kind: JsonKind) -> bool {
///     match kind {
///         JsonKind::Array | JsonKind::Object => true,
///         JsonKind::Null | JsonKind::Boolean | JsonKind::Number | JsonKind::String => false,
///     }
/// }
/// ```
pub enum JsonKind {
    /// The JSON literal `null`.
    Null,
    /// A JSON `true` or `false` literal.
    Boolean,
    /// An exact JSON number token, with no binary64 rounding.
    Number,
    /// A JSON string, including preserved escaped unpaired UTF-16 units.
    String,
    /// An ordered JSON array.
    Array,
    /// An ordered member sequence; duplicate names remain representable.
    Object,
}
/// Original-source coordinates: zero-based byte offset, one-based line and byte column.
///
/// `Display` writes `line L, column C, byte B` only. The column counts UTF-8
/// bytes. The pointer remains available through [`Self::pointer`] and its field;
/// it is source-controlled text, so quote it when displaying it explicitly.
///
/// Serialization writes pointer fields as ordinary JSON strings, replacing
/// unpaired UTF-16 units with U+FFFD. Stored pointers stay exact for locating
/// and editing.
///
/// Later versions may add fields: read them by name and match with `..`.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SourceLocation {
    /// Exact RFC 6901 pointer: from the value, document or resource the location was asked of (`locate`), or from the source's root (findings, [`JsonRef::location`]); an empty pointer means that root. `None` only when the location precedes any value, as a syntax error does. Duplicate member occurrences can share a pointer, so use byte coordinates to distinguish them.
    pub pointer: Option<Pointer>,
    /// Zero-based token-start or refusal offset into original UTF-8 bytes.
    pub byte_offset: usize,
    /// One-based line number in original source, counting newline bytes.
    pub line: usize,
    /// One-based UTF-8 byte column; convert against source before using a UTF-16 editor column.
    pub byte_column: usize,
}
impl SourceLocation {
    /// Borrow the exact pointer deliberately; diagnostic formatting shows only byte coordinates.
    pub fn pointer(&self) -> Option<&Pointer> {
        self.pointer.as_ref()
    }
}
/// An immutable exact JSON value. Cloning retains storage, without re-parsing.
#[derive(Clone)]
pub struct JsonValue {
    pub(crate) owner: Arc<Arena>,
    pub(crate) id: Id,
}
/// A cheap borrowed view. Use `to_owned` to retain it beyond its parent's lifetime.
#[derive(Clone, Copy)]
pub struct JsonRef<'a> {
    pub(crate) owner: &'a Arc<Arena>,
    pub(crate) id: Id,
}
impl std::fmt::Debug for JsonRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsonRef")
            .field("kind", &self.kind())
            .field("bytes", &self.encoded_len())
            .finish_non_exhaustive()
    }
}

/// An exact borrowed JSON string. Equality compares decoded UTF-16 units;
/// scalar conversion is optional and never replaces unpaired units.
#[derive(Clone, Copy)]
pub struct JsonStringRef<'a> {
    json: JsonRef<'a>,
}
impl fmt::Debug for JsonStringRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("JsonStringRef").field(&self.json).finish()
    }
}
impl<'a> JsonStringRef<'a> {
    /// Unicode scalar text, or None when the string contains an unpaired unit.
    /// Parsed and ordinary strings are borrowed; a string backed by native bytes
    /// yields its canonical Base64, allocated on each call. Use
    /// [`JsonRef::native_octets`] for the bytes without copying.
    pub fn as_str(self) -> Option<Cow<'a, str>> {
        self.json.as_str()
    }
    /// Iterate decoded UTF-16 units without allocating, preserving unpaired
    /// units; a string backed by native bytes streams its canonical Base64.
    pub fn utf16_units(self) -> impl Iterator<Item = u16> + 'a {
        Logical::of(self.json).into_iter().flat_map(Logical::units)
    }
    /// Borrow the exact authored token and its original source location.
    pub fn json(self) -> JsonRef<'a> {
        self.json
    }
    /// Compare decoded units with Unicode scalar text, independent of escape spelling.
    pub fn eq_str(self, scalar: &str) -> bool {
        Logical::of(self.json) == Some(Logical::Scalar(scalar))
    }
}
impl PartialEq for JsonStringRef<'_> {
    fn eq(&self, other: &Self) -> bool {
        Logical::of(self.json) == Logical::of(other.json)
    }
}
impl Eq for JsonStringRef<'_> {}
impl PartialEq<&str> for JsonStringRef<'_> {
    fn eq(&self, other: &&str) -> bool {
        self.eq_str(other)
    }
}
/// An object member; names are exact JSON strings and can preserve lone UTF-16 units.
///
/// [`JsonRef::members`] yields these. A JSON member is exactly a name and a
/// value, so, unlike the SDK's other output records, this one stays exhaustive:
/// a pattern may name both fields without `..`.
/// ```
/// # use openbindings_internal_json as openbindings;
/// use openbindings::{JsonMember, JsonValue};
/// let object = JsonValue::parse(r#"{"id":7}"#).unwrap();
/// for JsonMember { name, value } in object.view().members().unwrap() {
///     assert_eq!((&*name.text(), &*value.text()), (r#""id""#, "7"));
/// }
/// ```
#[derive(Clone, Copy, Debug)]
pub struct JsonMember<'a> {
    /// Exact original member-name string, including its token coordinates.
    pub name: JsonRef<'a>,
    /// Borrowed exact member value in source order.
    pub value: JsonRef<'a>,
}
impl JsonValue {
    /// Parse UTF-8 JSON under [`JsonLimits::default`], copying source into an immutable arena. Preserves number spelling, duplicate members and escaped unpaired UTF-16 units; no normative validation is performed.
    ///
    /// # Errors
    /// Returns an input error for invalid UTF-8, a byte order mark, invalid JSON syntax, or an exceeded admission limit.
    pub fn parse(input: impl AsRef<[u8]>) -> Result<Self, InputError> {
        Self::parse_with_limits(input, JsonLimits::default())
    }
    /// Parse with explicit finite admission limits. Refuses invalid UTF-8, a byte order mark, invalid syntax or exhausted limits; does not coerce or discard JSON data.
    ///
    /// # Errors
    /// Returns an input error for invalid UTF-8, a byte order mark, invalid JSON syntax, or an exceeded admission limit.
    pub fn parse_with_limits(
        input: impl AsRef<[u8]>,
        limits: JsonLimits,
    ) -> Result<Self, InputError> {
        let bytes = input.as_ref();
        if bytes.len() > limits.max_bytes {
            return Err(byte_limit(bytes, limits));
        }
        let owner = Arena::parse(bytes, arena_limits(limits))
            .map_err(|problem| admission(problem, bytes))?;
        Ok(Self { owner, id: 0 })
    }
    /// Parse the first JSON value under [`JsonLimits::default`]. See
    /// [`Self::parse_prefix_with_limits`] for buffer, offset and retry semantics.
    ///
    /// # Errors
    /// Returns [`JsonPrefixError::Incomplete`] while the value's boundary is
    /// unknown, or [`JsonPrefixError::Invalid`] for an admission failure.
    pub fn parse_prefix(input: impl AsRef<[u8]>) -> Result<(Self, usize), JsonPrefixError> {
        Self::parse_prefix_with_limits(input, JsonLimits::default())
    }
    /// Parse one exact value from a byte buffer, with explicit admission limits.
    /// Returns the value and its exclusive token-end byte offset in `input`.
    /// Leading JSON whitespace is included in that offset and the retained
    /// source. Trailing whitespace and all following bytes are left to the host,
    /// even if they are invalid UTF-8. Only the admitted value and constant
    /// lookahead are inspected or validated. The byte cap covers `input[..end]`;
    /// depth and node limits match [`Self::parse_with_limits`].
    ///
    /// Locations in the returned value and in admission errors count from the
    /// start of the supplied slice, including any leading whitespace in it.
    /// Byte offsets are zero-based. Lines and UTF-8 byte columns are one-based.
    ///
    /// A number ending at the buffer end is always incomplete: `12` could become
    /// `123` or `12e3`. At known EOF, pass an incomplete remainder to
    /// [`Self::parse_with_limits`], which accepts the final number or returns its
    /// usual refusal for truncated or invalid input. Complete strings, containers
    /// and literals need no lookahead. Adjacent values are accepted; the host
    /// chooses its separator rule and handles an empty sequence itself.
    ///
    /// This stateless call reparses from the start on each retry and copies only
    /// the admitted source on success. After [`JsonPrefixError::Incomplete`],
    /// retain the buffer. For a file or batch whose producer keeps writing,
    /// append at least the current buffer length before retrying, unless EOF or
    /// a limit is reached first. This geometric rule keeps cumulative work
    /// linear; the `json_sequence` host example in `openbindings` uses it.
    /// Waiting for that growth can stall a request/reply peer that sends one
    /// message and waits for a reply. Retrying on every read avoids that wait,
    /// but repeatedly reparses the buffer and can make cumulative work quadratic.
    /// If the protocol has its own delimiter, such as newline-delimited JSON or
    /// MCP over stdio, find the delimiter and parse the complete message once.
    /// The host owns framing, reads and retry scheduling.
    ///
    /// # Errors
    /// Returns [`JsonPrefixError::Incomplete`] for a truncated value, empty or
    /// whitespace-only buffer, or ambiguous numeric end. Invalid UTF-8 within
    /// the value, a byte order mark, malformed syntax and exceeded limits return
    /// [`JsonPrefixError::Invalid`]. A prefix no continuation can make valid is
    /// invalid immediately.
    ///
    /// ```
    /// # use openbindings_internal_json as openbindings;
    /// use openbindings::{JsonLimits, JsonPrefixError, JsonValue};
    /// assert_eq!(JsonValue::parse_prefix(b"12").unwrap_err(), JsonPrefixError::Incomplete);
    /// // At known EOF, use whole-text admission for an incomplete remainder.
    /// let value = JsonValue::parse_with_limits(b"12", JsonLimits::default())?;
    /// assert_eq!(value.text(), "12");
    /// let (value, end) = JsonValue::parse_prefix(b" \n{}[]\xff").unwrap();
    /// assert_eq!((&*value.text(), end), ("{}", 4));
    /// # Ok::<(), openbindings::InputError>(())
    /// ```
    pub fn parse_prefix_with_limits(
        input: impl AsRef<[u8]>,
        limits: JsonLimits,
    ) -> Result<(Self, usize), JsonPrefixError> {
        let bytes = input.as_ref();
        // A number exactly at the cap may end before one uncharged delimiter.
        let bounded = &bytes[..bytes.len().min(limits.max_bytes.saturating_add(1))];
        match Arena::parse_prefix(bounded, arena_limits(limits)) {
            Ok((owner, end)) if end <= limits.max_bytes => Ok((Self { owner, id: 0 }, end)),
            Ok(_) => Err(JsonPrefixError::Invalid(byte_limit(bytes, limits))),
            Err(problem) => Err(prefix_error(problem, bytes, limits)),
        }
    }
    /// Parse as [`Self::parse_with_limits`] does, taking the bytes: the value
    /// keeps them as its source instead of a copy, so a caller that hands over
    /// its buffer holds one copy of the text, not two.
    ///
    /// # Errors
    /// Returns an input error for invalid UTF-8, a byte order mark, invalid JSON syntax, or an exceeded admission limit.
    pub fn parse_owned_with_limits(input: Vec<u8>, limits: JsonLimits) -> Result<Self, InputError> {
        if input.len() > limits.max_bytes {
            return Err(byte_limit(&input, limits));
        }
        Arena::parse_owned(input, arena_limits(limits))
            .map(|owner| JsonValue { owner, id: 0 })
            .map_err(|(problem, bytes)| admission(problem, &bytes))
    }
    /// Borrow this value without incrementing its storage owner count.
    pub fn view(&self) -> JsonRef<'_> {
        JsonRef {
            owner: &self.owner,
            id: self.id,
        }
    }
    /// This value's exact JSON text, as [`Self::export_json`]: a parsed value
    /// borrows its original token, excluding surrounding whitespace; use
    /// [`Self::original_source`] for the complete source. A native value's
    /// text is owned, so keep the result rather than asking again.
    pub fn text(&self) -> Cow<'_, str> {
        self.export_json()
    }
    /// This value's JSON text as bytes, as [`Self::text`]: borrowed for a
    /// parsed value, owned for a native one.
    ///
    /// The original snapshot cannot be mutated through the returned bytes.
    /// ```compile_fail,E0594
    /// # use openbindings_internal_json as openbindings;
    /// let value = openbindings::JsonValue::parse("7").unwrap();
    /// value.bytes()[0] = b'8';
    /// ```
    pub fn bytes(&self) -> Cow<'_, [u8]> {
        cow_bytes(self.export_json())
    }
    /// Entire source backing the view, including whitespace and any containing value.
    /// Source locations refer to these bytes; `bytes` returns only this value's token.
    ///
    /// A parsed value borrows the admitted source exactly. A native value has
    /// no source: this is its whole root's [`JsonRef::export_json`], even when
    /// this value is a retained subtree.
    /// ```
    /// # use openbindings_internal_json as openbindings;
    /// use std::borrow::Cow;
    /// let value = openbindings::JsonValue::parse(" [1, 2]\n").unwrap();
    /// assert!(matches!(value.original_source(), Cow::Borrowed(b" [1, 2]\n")));
    /// let child = value.at("/1").unwrap().to_owned();
    /// assert_eq!(&*child.original_source(), b" [1, 2]\n");
    /// ```
    pub fn original_source(&self) -> Cow<'_, [u8]> {
        if self.owner.is_native() {
            cow_bytes(
                JsonRef {
                    owner: &self.owner,
                    id: 0,
                }
                .export_json(),
            )
        } else {
            Cow::Borrowed(self.owner.source().as_bytes())
        }
    }
    /// Return the exact token category without conversion.
    pub fn kind(&self) -> JsonKind {
        self.view().kind()
    }
    /// Borrow the first member with this decoded name; returns `None` for absent or non-object lookups. Duplicate names are preserved; this inspection does not disambiguate them.
    pub fn get(&self, name: &str) -> Option<JsonRef<'_>> {
        self.view().get(name)
    }
    /// Resolve a relative RFC 6901 pointer; empty selects this value. Malformed or absent paths return `None`; repeated names select the first occurrence.
    pub fn at(&self, pointer: &str) -> Option<JsonRef<'_>> {
        self.view().at(pointer)
    }
    /// Allocate original-source coordinates, including its exact escaped pointer.
    pub fn location(&self) -> SourceLocation {
        self.view().location()
    }
    /// Resolve an exact pointer relative to this value, as [`Self::at`] resolves
    /// text; a segment holding an unpaired UTF-16 unit names exactly its member.
    pub fn at_pointer(&self, pointer: &Pointer) -> Option<JsonRef<'_>> {
        self.view().at_pointer(pointer)
    }
    /// Locate an exact pointer relative to this value, such as a problem's
    /// instance: see [`JsonRef::locate`].
    pub fn locate(&self, pointer: &Pointer) -> Option<SourceLocation> {
        self.view().locate(pointer)
    }
    /// Create a standalone exact boolean snapshot.
    pub fn boolean(value: bool) -> Self {
        Self::parse(if value { "true" } else { "false" }).expect("constant JSON")
    }
    /// Create a standalone exact JSON null snapshot.
    pub fn null() -> Self {
        Self::parse("null").expect("constant JSON")
    }
    /// Create an escaped JSON string from Unicode scalar text, subject to default input limits.
    /// To admit a larger string, encode it as JSON text and pass that text to
    /// [`Self::parse_with_limits`] with a larger [`JsonLimits::max_bytes`].
    ///
    /// # Errors
    /// Returns an input error if the encoded string exceeds the default JSON admission limits.
    pub fn string(value: &str) -> Result<Self, InputError> {
        Self::string_with_limits(value, JsonLimits::default())
    }
    /// Encode a JSON string under the caller's admission limits.
    ///
    /// # Errors
    /// Returns an input error when the encoded value exceeds a limit.
    pub fn string_with_limits(value: &str, limits: JsonLimits) -> Result<Self, InputError> {
        // Count with the same serializer before allocating any encoded output.
        // A string is immutable and its serialization cannot fail except when
        // this writer stops at the byte limit. This also preserves serde_json's
        // exact escape spelling for accepted strings.
        struct EncodedSize {
            bytes: usize,
            max: usize,
        }
        impl std::io::Write for EncodedSize {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if bytes.len() > self.max - self.bytes {
                    return Err(std::io::ErrorKind::FileTooLarge.into());
                }
                self.bytes += bytes.len();
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut size = EncodedSize {
            bytes: 0,
            max: limits.max_bytes,
        };
        serde_json::to_writer(&mut size, value).map_err(|_| InputError {
            kind: InputErrorKind::Limit,
            byte_offset: limits.max_bytes,
            line: 1,
            byte_column: 1,
            code: "byte-limit",
        })?;
        let mut bytes = Vec::with_capacity(size.bytes);
        serde_json::to_writer(&mut bytes, value).expect("a Rust string serializes as JSON");
        Self::parse_with_limits(bytes, limits)
    }
    /// Create a standalone exact signed 64-bit integer without floating-point conversion.
    pub fn integer(value: i64) -> Self {
        Self::parse(value.to_string()).expect("an integer is JSON")
    }
    /// Duplicate names are retained for inspection, never silently overwritten.
    pub fn has_duplicate_names(&self) -> bool {
        self.owner.has_duplicate_names(self.id)
    }
    /// Exact semantic equality; ambiguous duplicate-member values have no equality verdict.
    pub fn semantic_eq(&self, other: &Self) -> Option<bool> {
        if self.has_duplicate_names() || other.has_duplicate_names() {
            None
        } else {
            Some(equal(self.view(), other.view()))
        }
    }
}
impl<'a> JsonRef<'a> {
    /// Retain the backing arena for this subtree without reparsing. The returned owner remains valid after the parent is dropped and can retain the entire original source.
    pub fn to_owned(self) -> JsonValue {
        JsonValue {
            owner: self.owner.clone(),
            id: self.id,
        }
    }
    /// This selection's exact JSON text, as [`Self::export_json`]: a parsed
    /// value borrows exactly its token from the source, excluding surrounding
    /// whitespace but keeping any within it; a native value's text is owned.
    /// ```
    /// # use openbindings_internal_json as openbindings;
    /// use std::borrow::Cow;
    /// let value = openbindings::JsonValue::parse(r#" {"a": [1.50, "A"]} "#).unwrap();
    /// let a = value.at("/a").unwrap();
    /// assert!(matches!(a.text(), Cow::Borrowed(r#"[1.50, "A"]"#)));
    /// ```
    pub fn text(self) -> Cow<'a, str> {
        self.export_json()
    }
    /// Return the JSON token category without conversion.
    pub fn kind(self) -> JsonKind {
        match self.owner.nodes[self.id].kind {
            Kind::Null => JsonKind::Null,
            Kind::Bool(_) => JsonKind::Boolean,
            Kind::Number(_) => JsonKind::Number,
            Kind::String { .. } => JsonKind::String,
            Kind::Array { .. } => JsonKind::Array,
            Kind::Object { .. } => JsonKind::Object,
        }
    }
    /// Decoded Unicode scalar text for a string; returns `None` for non-strings or unpaired UTF-16 units. Use [`Self::utf16_units`] for the latter.
    /// Parsed and ordinary strings are borrowed; a string backed by native bytes
    /// yields its canonical Base64, allocated on each call. Use
    /// [`Self::native_octets`] for the bytes without copying.
    pub fn as_str(self) -> Option<Cow<'a, str>> {
        self.owner.logical_string(self.id)
    }
    /// Borrow an exact string, including unpaired UTF-16; None means a non-string.
    pub fn as_string(self) -> Option<JsonStringRef<'a>> {
        (self.kind() == JsonKind::String).then_some(JsonStringRef { json: self })
    }
    /// Allocate decoded UTF-16 units for a string, preserving unpaired units; returns `None` for non-strings.
    pub fn utf16_units(self) -> Option<Vec<u16>> {
        self.owner.units(self.id)
    }
    /// Return the boolean value, or `None` for any other JSON kind.
    pub fn as_bool(self) -> Option<bool> {
        if let Kind::Bool(b) = self.owner.nodes[self.id].kind {
            Some(b)
        } else {
            None
        }
    }
    /// Borrow the exact numeric token without rounding; returns `None` for non-numbers.
    /// Parsed and native numbers alike borrow their stored spelling.
    pub fn number_text(self) -> Option<&'a str> {
        (self.kind() == JsonKind::Number).then(|| self.owner.raw(self.id))
    }
    /// Borrow an exact number to compare or read without rounding; None means a non-number.
    pub fn as_number(self) -> Option<crate::JsonNumberRef<'a>> {
        (self.kind() == JsonKind::Number).then_some(crate::JsonNumberRef { json: self })
    }
    /// Borrow the first object member with this decoded name; absent or non-object lookup returns `None`. Use members() to inspect duplicate occurrences.
    pub fn get(self, name: &str) -> Option<Self> {
        self.owner.get(self.id, name).map(|id| Self {
            owner: self.owner,
            id,
        })
    }
    /// Resolve an RFC 6901 pointer relative to this view. Empty means this value; invalid escapes, noncanonical array indices or unavailable targets return `None`; repeated object names select the first occurrence.
    pub fn at(self, pointer: &str) -> Option<Self> {
        self.owner.at_from(self.id, pointer).map(|id| Self {
            owner: self.owner,
            id,
        })
    }
    /// Return array element or object member count, including repeated object names; return `None` for scalars.
    pub fn len(self) -> Option<usize> {
        match self.owner.nodes[self.id].kind {
            Kind::Array { len, .. } | Kind::Object { len, .. } => Some(len as usize),
            _ => None,
        }
    }
    /// Return whether an array/object has zero entries, or `None` for scalars.
    pub fn is_empty(self) -> Option<bool> {
        self.len().map(|n| n == 0)
    }
    /// Borrow a zero-based array element; return `None` for non-arrays or an out-of-range index.
    pub fn element(self, index: usize) -> Option<Self> {
        self.owner.elements(self.id)?.get(index).map(|&id| Self {
            owner: self.owner,
            id: id as usize,
        })
    }
    /// Iterate borrowed array elements in order; return `None` for non-arrays. The iterator borrows the original arena.
    pub fn elements(self) -> Option<impl ExactSizeIterator<Item = Self> + 'a> {
        let items = self.owner.elements(self.id)?;
        Some(items.iter().map(move |&id| Self {
            owner: self.owner,
            id: id as usize,
        }))
    }
    /// Iterate every borrowed object member in source order, including duplicates; return `None` for non-objects.
    pub fn members(self) -> Option<impl ExactSizeIterator<Item = JsonMember<'a>> + 'a> {
        let names = self.owner.member_names(self.id)?;
        // A member's value is the node after its name.
        Some(names.iter().map(move |&name| JsonMember {
            name: Self {
                owner: self.owner,
                id: name as usize,
            },
            value: Self {
                owner: self.owner,
                id: name as usize + 1,
            },
        }))
    }
    /// Resolve an exact pointer relative to this view, as [`Self::at`] resolves
    /// text; a segment holding an unpaired UTF-16 unit names exactly its member.
    /// Repeated object names select the first occurrence.
    pub fn at_pointer(self, pointer: &Pointer) -> Option<Self> {
        if let Some(text) = pointer.as_str() {
            return self.at(text);
        }
        let mut current = self;
        for segment in pointer.unit_segments() {
            current = match current.kind() {
                JsonKind::Object => {
                    current
                        .members()?
                        .find(|member| {
                            member
                                .name
                                .as_string()
                                .is_some_and(|name| name.utf16_units().eq(segment.iter().copied()))
                        })?
                        .value
                }
                JsonKind::Array => {
                    let index = String::from_utf16(&segment).ok()?;
                    if index.is_empty()
                        || (index.len() > 1 && index.starts_with('0'))
                        || !index.bytes().all(|b| b.is_ascii_digit())
                    {
                        return None;
                    }
                    current.element(index.parse().ok()?)?
                }
                _ => return None,
            };
        }
        Some(current)
    }
    /// Locate an exact pointer relative to this view, such as a value problem's
    /// instance, in the text the view was parsed from: the node's byte offset,
    /// line and UTF-8 byte column, found by one pass over the bytes before it, with the
    /// given pointer. Nothing is computed until asked, and nothing is retained.
    /// `None` when the pointer names no node.
    pub fn locate(self, pointer: &Pointer) -> Option<SourceLocation> {
        let node = self.at_pointer(pointer)?;
        let byte_offset = node.owner.nodes[node.id].span.start;
        let (line, byte_column) = node.owner.line_and_column(byte_offset);
        Some(SourceLocation {
            pointer: Some(pointer.clone()),
            byte_offset,
            line,
            byte_column,
        })
    }
    /// Allocate coordinates in the complete original source, even when this view
    /// is a subtree: its exact pointer from that source's root, with line and
    /// UTF-8 byte column found from the byte offset. A value built rather than parsed is
    /// located in its exact serialization.
    pub fn location(self) -> SourceLocation {
        let byte_offset = self.owner.nodes[self.id].span.start;
        let (line, byte_column) = self
            .owner
            .position(byte_offset)
            .expect("a node begins on a UTF-8 boundary");
        SourceLocation {
            pointer: Some(self.owner.exact_pointer(self.id)),
            byte_offset,
            line,
            byte_column,
        }
    }
}
// JSON text as bytes, moving rather than copying owned text.
fn cow_bytes(text: Cow<'_, str>) -> Cow<'_, [u8]> {
    match text {
        Cow::Borrowed(text) => Cow::Borrowed(text.as_bytes()),
        Cow::Owned(text) => Cow::Owned(text.into_bytes()),
    }
}
/// A string's exact text: its scalar text, or, for one holding an unpaired
/// unit, its UTF-16 units read from its token, compared as read.
enum Key<'a> {
    Scalar(&'a str),
    Units(crate::raw::Utf16<'a>),
}
impl PartialEq for Key<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Key::Scalar(a), Key::Scalar(b)) => a == b,
            (Key::Units(a), Key::Units(b)) => a.clone().eq(b.clone()),
            _ => false,
        }
    }
}
impl Eq for Key<'_> {}
impl Ord for Key<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, other) {
            (Key::Scalar(a), Key::Scalar(b)) => a.as_bytes().cmp(b.as_bytes()),
            (Key::Units(a), Key::Units(b)) => a.clone().cmp(b.clone()),
            (Key::Scalar(_), Key::Units(_)) => Ordering::Less,
            (Key::Units(_), Key::Scalar(_)) => Ordering::Greater,
        }
    }
}
impl PartialOrd for Key<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
// Member names are never backed by native bytes, so a name's scalar text is
// always borrowed.
fn key(value: JsonRef<'_>) -> Key<'_> {
    if let Some(s) = value.owner.string(value.id) {
        Key::Scalar(s)
    } else {
        Key::Units(
            value
                .owner
                .unpaired_units(value.id)
                .expect("member name is a string"),
        )
    }
}
/// A string's logical text, read without allocating: native octets, whose
/// text is their canonical Base64; borrowed scalar text; or the units of one
/// holding an unpaired unit.
#[derive(Clone)]
enum Logical<'a> {
    Octets(&'a [u8]),
    Scalar(&'a str),
    Units(crate::raw::Utf16<'a>),
}
impl<'a> Logical<'a> {
    /// `None` for a non-string.
    fn of(value: JsonRef<'a>) -> Option<Self> {
        if let Some(octets) = value.native_octets() {
            Some(Self::Octets(octets))
        } else if let Some(s) = value.owner.string(value.id) {
            Some(Self::Scalar(s))
        } else {
            value.owner.unpaired_units(value.id).map(Self::Units)
        }
    }
    fn units(self) -> impl Iterator<Item = u16> + 'a {
        let (octets, scalar, units) = match self {
            Self::Octets(octets) => (Some(octets), None, None),
            Self::Scalar(s) => (None, Some(s), None),
            Self::Units(units) => (None, None, Some(units)),
        };
        octets
            .into_iter()
            .flat_map(|octets| crate::backend::base64_bytes(octets).map(u16::from))
            .chain(scalar.into_iter().flat_map(str::encode_utf16))
            .chain(units.into_iter().flatten())
    }
}
impl PartialEq for Logical<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            // Canonical Base64 is injective: equal text means equal octets.
            (Self::Octets(a), Self::Octets(b)) => a == b,
            (Self::Scalar(a), Self::Scalar(b)) => a == b,
            // Base64 is ASCII, so its bytes compare as the scalar's UTF-8.
            (Self::Octets(octets), Self::Scalar(s)) | (Self::Scalar(s), Self::Octets(octets)) => {
                crate::backend::base64_bytes(octets).eq(s.bytes())
            }
            (Self::Units(a), Self::Units(b)) => a.clone().eq(b.clone()),
            // An unpaired unit is a surrogate, which scalar text and Base64 never hold.
            _ => false,
        }
    }
}
pub(crate) fn equal(left: JsonRef<'_>, right: JsonRef<'_>) -> bool {
    let mut stack = vec![(left, right)];
    while let Some((left, right)) = stack.pop() {
        if left.kind() != right.kind() {
            return false;
        }
        match left.kind() {
            JsonKind::Null => {}
            JsonKind::Boolean => {
                if left.as_bool() != right.as_bool() {
                    return false;
                }
            }
            JsonKind::String => {
                if Logical::of(left) != Logical::of(right) {
                    return false;
                }
            }
            JsonKind::Number => {
                let left = left.number_text().expect("a number");
                if Decimal::parse(left) != Decimal::parse(right.number_text().expect("a number")) {
                    return false;
                }
            }
            JsonKind::Array => {
                if left.len() != right.len() {
                    return false;
                }
                stack.extend(left.elements().unwrap().zip(right.elements().unwrap()));
            }
            JsonKind::Object => {
                if left.len() != right.len() {
                    return false;
                }
                let index: BTreeMap<_, _> = right
                    .members()
                    .unwrap()
                    .map(|m| (key(m.name), m.value))
                    .collect();
                for m in left.members().unwrap() {
                    let Some(value) = index.get(&key(m.name)) else {
                        return false;
                    };
                    stack.push((m.value, *value));
                }
            }
        }
    }
    true
}
impl fmt::Debug for JsonValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsonValue")
            .field("kind", &self.kind())
            .field("bytes", &self.encoded_len())
            .finish()
    }
}
impl Serialize for JsonValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let payload = crate::conversion::ExactText(self);
        // Inside a checked conversion on this thread, offer this value so the
        // conversion can admit it from its arena instead of parsing its text
        // again. Outside one this costs one thread-local read: nothing is
        // cloned and the offer slot is untouched. Only the conversion takes it.
        let _offer = crate::conversion::Offer::new(self, &payload);
        serializer.serialize_newtype_struct(crate::conversion::EXACT_TOKEN, &payload)
    }
}
impl<'de> Deserialize<'de> for JsonValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<serde_json::value::RawValue>::deserialize(deserializer)?;
        Self::parse(raw.get()).map_err(serde::de::Error::custom)
    }
}

impl fmt::Display for SourceLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (line, column, byte) = (self.line, self.byte_column, self.byte_offset);
        write!(f, "line {line}, column {column}, byte {byte}")
    }
}
impl std::fmt::Debug for SourceLocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceLocation")
            .field("byte_offset", &self.byte_offset)
            .field("line", &self.line)
            .field("byte_column", &self.byte_column)
            .finish_non_exhaustive()
    }
}
// The refusal for a document longer than the admitted bytes, made before
// anything is parsed. Its coordinates are counted over the admitted prefix only,
// on this failure path, so they agree with the offset.
fn byte_limit(bytes: &[u8], limits: JsonLimits) -> InputError {
    let location = crate::backend::input_location(bytes, limits.max_bytes);
    InputError {
        kind: InputErrorKind::Limit,
        byte_offset: limits.max_bytes,
        line: location.line,
        byte_column: location.byte_column,
        code: "byte-limit",
    }
}
fn arena_limits(limits: JsonLimits) -> Limits {
    Limits {
        max_depth: limits.max_depth,
        max_nodes: limits.max_nodes.min(u32::MAX as usize),
    }
}
fn prefix_error(problem: Problem, bytes: &[u8], limits: JsonLimits) -> JsonPrefixError {
    if problem.offset > limits.max_bytes
        || (problem.is_incomplete() && bytes.len() > limits.max_bytes)
    {
        JsonPrefixError::Invalid(byte_limit(bytes, limits))
    } else if problem.is_incomplete() {
        JsonPrefixError::Incomplete
    } else {
        JsonPrefixError::Invalid(admission(problem, bytes))
    }
}
fn admission(p: Problem, bytes: &[u8]) -> InputError {
    let location = crate::backend::input_location(bytes, p.offset);
    InputError {
        line: location.line,
        byte_column: location.byte_column,
        kind: match p.code {
            "utf8" => InputErrorKind::InvalidUtf8,
            "bom" => InputErrorKind::ByteOrderMark,
            "depth-limit" | "node-limit" => InputErrorKind::Limit,
            _ => InputErrorKind::Syntax,
        },
        byte_offset: p.offset,
        code: p.code,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn string_encoding_and_admission_match_serialized_input() {
        let controls: String = (0..=0x7f).map(char::from).collect();
        for value in ["", "plain text", "\"\\\n\r\t\u{8}\u{c}", "é𝄞", &controls] {
            let encoded = serde_json::to_vec(value).unwrap();
            for max_bytes in 0..=encoded.len() + 1 {
                let limits = JsonLimits {
                    max_bytes,
                    ..JsonLimits::default()
                };
                let expected = JsonValue::parse_with_limits(&encoded, limits);
                let actual = JsonValue::string_with_limits(value, limits);
                assert_eq!(
                    actual.as_ref().map(JsonValue::text),
                    expected.as_ref().map(JsonValue::text)
                );
                if let Ok(actual) = actual {
                    assert!(matches!(
                        actual.view().as_str(),
                        Some(Cow::Borrowed(text)) if text == value
                    ));
                }
            }
        }
    }
    #[test]
    fn input_errors_display_what_was_expected_and_where() {
        let error = JsonValue::parse(r#"{"a" "#).unwrap_err();
        assert_eq!(
            (error.code, error.byte_offset, error.to_string()),
            (
                "colon",
                5,
                "expected a colon after the member name at byte 5".to_owned()
            )
        );
        // Every code the parser and admission emit, from real input.
        let limited = |limits| JsonValue::parse_with_limits("[0]", limits).unwrap_err();
        let errors = [
            JsonValue::parse(b"\xff").unwrap_err(),
            JsonValue::parse(b"\xef\xbb\xbf{}").unwrap_err(),
            JsonValue::parse("[0 1]").unwrap_err(),
            JsonValue::parse("{1:0}").unwrap_err(),
            error,
            JsonValue::parse("0 0").unwrap_err(),
            JsonValue::parse("-x").unwrap_err(),
            JsonValue::parse("1.").unwrap_err(),
            JsonValue::parse("1e").unwrap_err(),
            JsonValue::parse("]").unwrap_err(),
            JsonValue::parse("nulx").unwrap_err(),
            JsonValue::parse("\"").unwrap_err(),
            JsonValue::parse("\"\u{0}\"").unwrap_err(),
            JsonValue::parse(r#""\q""#).unwrap_err(),
            JsonValue::parse(r#""\uGGGG""#).unwrap_err(),
            limited(JsonLimits {
                max_bytes: 0,
                ..JsonLimits::default()
            }),
            limited(JsonLimits {
                max_depth: 0,
                ..JsonLimits::default()
            }),
            limited(JsonLimits {
                max_nodes: 0,
                ..JsonLimits::default()
            }),
        ];
        let mut codes = std::collections::BTreeSet::new();
        for error in errors {
            let description = input_error_description(error.code).expect(error.code);
            assert_eq!(
                error.to_string(),
                format!("{description} at byte {}", error.byte_offset)
            );
            codes.insert(error.code);
        }
        // Constructed strings likewise report the admission failure.
        let string = JsonValue::string_with_limits(
            "abc",
            JsonLimits {
                max_bytes: 2,
                ..JsonLimits::default()
            },
        )
        .unwrap_err();
        assert_eq!(string.code(), "byte-limit");
        assert_eq!(
            string.to_string(),
            "the input exceeds the admitted byte limit at byte 2"
        );
        let over = JsonValue::parse_with_limits(
            "[0]",
            JsonLimits {
                max_bytes: 2,
                ..JsonLimits::default()
            },
        )
        .unwrap_err();
        assert_eq!(
            over.to_string(),
            "the input exceeds the admitted byte limit at byte 2"
        );
        assert_eq!(codes.len(), 18);
        // A code the parser does not emit is written as itself.
        let mut renamed = JsonValue::parse("]").unwrap_err();
        renamed.code = "application-code";
        assert_eq!(renamed.to_string(), "application-code at byte 0");
    }
    #[test]
    fn locations_display_only_coordinates_and_retain_their_pointer() {
        let value = JsonValue::parse("{\n \"a/b\": [true],\n \"\\ud800\": 0}").unwrap();
        let element = value.at("/a~1b/0").unwrap().location();
        assert_eq!(element.to_string(), "line 2, column 10, byte 11");
        assert_eq!(element.pointer().unwrap().as_str(), Some("/a~1b/0"));
        // Root and absent pointers have the same coordinate-only formatting.
        assert_eq!(value.location().to_string(), "line 1, column 1, byte 0");
        let syntax = SourceLocation {
            pointer: None,
            ..value.location()
        };
        assert_eq!(syntax.to_string(), "line 1, column 1, byte 0");
        let unpaired = value.view().members().unwrap().nth(1).unwrap().value;
        assert_eq!(
            unpaired.location().to_string(),
            "line 3, column 12, byte 29"
        );
        assert_eq!(
            serde_json::to_string(&unpaired.location()).unwrap(),
            r#"{"pointer":"/�","byte_offset":29,"line":3,"byte_column":12}"#
        );
    }
    #[test]
    fn retained_child_and_exact_serde() {
        let parent = JsonValue::parse(r#"{"n":9007199254740993,"v":null}"#).unwrap();
        let child = parent.get("n").unwrap().to_owned();
        drop(parent);
        assert_eq!(child.text(), "9007199254740993");
        assert_eq!(serde_json::to_string(&child).unwrap(), child.text());
    }
    #[test]
    fn exact_deep_equality() {
        for depth in [1, 256, 10000] {
            let a =
                JsonValue::parse(format!("{}1{}", "[".repeat(depth), "]".repeat(depth))).unwrap();
            let b =
                JsonValue::parse(format!("{}1.0{}", "[".repeat(depth), "]".repeat(depth))).unwrap();
            assert_eq!(a.semantic_eq(&b), Some(true));
            assert_eq!(serde_json::to_string(&a).unwrap(), a.text());
        }
    }
    #[test]
    fn members_and_presence() {
        let a = JsonValue::parse(r#"{"x":null,"y":{},"\ud800":1,"\ud800":2}"#).unwrap();
        assert_eq!(a.get("x").unwrap().kind(), JsonKind::Null);
        assert!(a.get("missing").is_none());
        assert_eq!(a.get("y").unwrap().len(), Some(0));
        assert!(a.has_duplicate_names());
        assert_eq!(a.semantic_eq(&a), None);
    }
    #[test]
    fn duplicate_queries_match_container_membership_and_bound_search_work() {
        let nested = r#"{"a":{"n":0,"n":1},"a":2,"b":[{}, {"\ud800":0,"\ud800":1}],"c":{"\u0061":0,"a":1},"tail":[]}"#;
        let wide = format!(
            "[{},{{\"clean\":true}}]",
            std::iter::repeat_n(r#"{"a":0,"a":1}"#, 4096)
                .collect::<Vec<_>>()
                .join(",")
        );
        for source in [nested, wide.as_str(), "[]", "null", r#"{"a":1}"#] {
            let root = JsonValue::parse(source).unwrap();
            let arena = &root.owner;
            assert!(arena.duplicates.windows(2).all(|pair| {
                arena.nodes[pair[0].1 as usize].span.start
                    < arena.nodes[pair[1].1 as usize].span.start
            }));
            for id in 0..arena.nodes.len() {
                let node = &arena.nodes[id];
                // Independent slow oracle: an entire duplicate-containing
                // object must lie within this value. Includes member-name
                // string nodes, which must never claim nested duplicates.
                let expected = arena.duplicates.iter().any(|&(object, _)| {
                    let inner = &arena.nodes[object as usize].span;
                    node.span.start <= inner.start && inner.end <= node.span.end
                });
                let value = JsonValue {
                    owner: arena.clone(),
                    id,
                };
                assert_eq!(value.has_duplicate_names(), expected, "node {id}");
            }
        }
    }
    #[test]
    fn limits_are_not_syntax() {
        let e = JsonValue::parse_with_limits(
            "[1]",
            JsonLimits {
                max_depth: 0,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(e.kind, InputErrorKind::Limit);
    }
    #[test]
    fn objects_compare_without_order_or_numeric_spelling() {
        let a = JsonValue::parse(r#"{"a":1,"b":[0e99,"\u0061"]}"#).unwrap();
        let b = JsonValue::parse(r#"{"b":[-0.0,"a"],"a":10e-1}"#).unwrap();
        assert_eq!(a.semantic_eq(&b), Some(true));
    }
    #[test]
    fn parsed_strings_borrow_scalar_text() {
        let value = JsonValue::parse(r#"["plain","a\n","\ud800",1,"+/8="]"#).unwrap();
        let at = |index| value.view().element(index).unwrap();
        for (index, expected) in [(0, "plain"), (1, "a\n"), (4, "+/8=")] {
            assert!(matches!(at(index).as_str(), Some(Cow::Borrowed(s)) if s == expected));
            let string = at(index).as_string().unwrap();
            assert!(matches!(string.as_str(), Some(Cow::Borrowed(s)) if s == expected));
            assert!(string.eq_str(expected));
            assert!(string.utf16_units().eq(expected.encode_utf16()));
            assert_eq!(at(index).native_octets(), None);
        }
        // Unpaired units stay exact and have no scalar text.
        assert_eq!(at(2).as_str(), None);
        let unpaired = at(2).as_string().unwrap();
        assert_eq!(unpaired.as_str(), None);
        assert_eq!(unpaired.utf16_units().collect::<Vec<_>>(), [0xd800u16]);
        assert!(!unpaired.eq_str("\u{fffd}"));
        assert_eq!(at(3).as_str(), None);
        let built = JsonValue::string("built").unwrap();
        assert!(matches!(
            built.view().as_str(),
            Some(Cow::Borrowed("built"))
        ));
    }
    #[test]
    fn native_octets_compare_as_canonical_base64_without_materializing() {
        let value = JsonValue::parse(r#"["aGk=","+/8=","-_8=","+/8","\ud800",""]"#).unwrap();
        let logical = |index| Logical::of(value.view().element(index).unwrap()).unwrap();
        let (hi, octets) = (Logical::Octets(b"hi"), Logical::Octets(&[0xfb, 0xff]));
        assert!(hi.clone().units().eq("aGk=".encode_utf16()));
        assert!(octets.clone().units().eq("+/8=".encode_utf16()));
        assert!(hi == logical(0) && logical(0) == hi);
        assert!(octets == logical(1) && logical(1) == octets);
        // Canonical alphabet and padding only; no prefix matches.
        assert!(octets != logical(2) && octets != logical(3));
        assert!(octets != logical(4) && logical(4) != octets);
        assert!(Logical::Octets(&[]) == logical(5));
        assert!(octets == Logical::Octets(&[0xfb, 0xff]));
        assert!(octets != hi && octets != Logical::Octets(&[0xfb]));
    }
    #[test]
    fn nested_strings_compare_by_logical_text() {
        let a = JsonValue::parse(r#"{"s":"a","n":[{"t":"\ud800"},"é"],"b":"+/8="}"#).unwrap();
        let b = JsonValue::parse(r#"{"b":"+/8=","n":[{"t":"\uD800"},"é"],"s":"a"}"#).unwrap();
        assert_eq!(a.semantic_eq(&b), Some(true));
        let c = JsonValue::parse(r#"{"s":"a","n":[{"t":"\udc00"},"é"],"b":"+/8="}"#).unwrap();
        assert_eq!(a.semantic_eq(&c), Some(false));
        let (left, right) = (a.get("s").unwrap(), b.get("s").unwrap());
        assert_eq!(left.as_string(), right.as_string());
        assert!(equal(left, right));
    }
}
