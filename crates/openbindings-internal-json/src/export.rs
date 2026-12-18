//! Compact JSON export of a selected value: the exact token of a parsed value,
//! or one iterative preorder walk of a native value's selection.
//!
//! A native arena keeps nodes in preorder, member names included, and gives
//! every node an absolute span whose length is its compact serialization. The
//! walk reads only the selection's own nodes: a node's first child is the next
//! node, the next sibling follows the previous sibling's last descendant, and a
//! container's closing bracket immediately follows the span of its last item.
//! It keeps no stack, no tree and no buffer of the whole output.
use crate::raw::{Arena, Id, Kind, Node};
use crate::{JsonRef, JsonValue};
use base64::prelude::*;
use std::{borrow::Cow, convert::Infallible, io};

/// An arena's complete root: the first node in preorder.
const ROOT: Id = 0;

/// One piece of a selection's compact JSON, in output order.
pub(crate) enum Step {
    /// Structural text: a bracket, a comma or a colon.
    Punct(&'static str),
    /// A scalar node, including a member-name string, for the caller to spell.
    Scalar(Id),
}

/// Why a walk or rendering stopped.
pub(crate) enum Fault<E> {
    /// The output refused a piece.
    Sink(E),
    /// The arena's nodes contradict the native preorder layout.
    Broken,
}

/// Walk the selection of a native arena once, in compact output order, with
/// no recursion and no allocation. Structural text comes from the walk;
/// scalars are left to `step` to spell.
pub(crate) fn walk<E>(
    arena: &Arena,
    selection: Id,
    mut step: impl FnMut(Step) -> Result<(), Fault<E>>,
) -> Result<(), Fault<E>> {
    let mut id = selection;
    loop {
        let Some(current) = arena.nodes.get(id) else {
            return Err(Fault::Broken);
        };
        match current.kind {
            Kind::Array { len, .. } | Kind::Object { len, .. } => {
                let (open, close) = brackets(current);
                step(Step::Punct(open))?;
                if len > 0 {
                    // The first child is the next node in preorder.
                    id += 1;
                    continue;
                }
                step(Step::Punct(close))?;
            }
            _ => step(Step::Scalar(id))?,
        }
        // `id` is complete: close each container it completes, then separate
        // the next sibling, stopping at the selection itself.
        let mut done = id;
        loop {
            if done == selection {
                return Ok(());
            }
            // `done` is `id` or one of its ancestors, each already read.
            let child = &arena.nodes[done];
            let parent = child.parent as usize;
            // A descendant's parent precedes it, at or after the selection;
            // this also refuses a root's `NO_PARENT`.
            if parent < selection || parent >= done {
                return Err(Fault::Broken);
            }
            let container = &arena.nodes[parent];
            if !container.is_container() {
                return Err(Fault::Broken);
            }
            let name = matches!(child.kind, Kind::String { name: true, .. });
            if !name && container.span.end.checked_sub(child.span.end) == Some(1) {
                step(Step::Punct(brackets(container).1))?;
                done = parent;
            } else {
                // A name's value follows it; any other item is followed by
                // the next item.
                step(Step::Punct(if name { ":" } else { "," }))?;
                break;
            }
        }
        // The next sibling follows the last node read.
        id += 1;
    }
}

fn brackets(node: &Node) -> (&'static str, &'static str) {
    match node.kind {
        Kind::Object { .. } => ("{", "}"),
        _ => ("[", "]"),
    }
}

/// The exact selected token of a parsed value; `None` for a native value.
fn token(arena: &Arena, id: Id) -> Option<&str> {
    (!arena.is_native()).then(|| arena.raw(id))
}

/// Write a selection's compact JSON to `put` in bounded pieces: a parsed
/// value's exact token, or a native value's walk.
fn render<E>(
    arena: &Arena,
    id: Id,
    put: &mut impl FnMut(&str) -> Result<(), E>,
) -> Result<(), Fault<E>> {
    if let Some(token) = token(arena, id) {
        return emit(put, token);
    }
    walk(arena, id, |step| match step {
        Step::Punct(text) => emit(put, text),
        Step::Scalar(id) => scalar(arena, id, put),
    })
}

/// Append a selection's compact JSON to `out`, for [`JsonRef::export_json`].
///
/// # Panics
/// Only if a built value's storage contradicts its own node layout.
fn append(arena: &Arena, id: Id, out: &mut String) {
    let rendered = render(arena, id, &mut |piece: &str| {
        out.push_str(piece);
        Ok::<(), Infallible>(())
    });
    match rendered {
        Ok(()) => {}
        Err(Fault::Sink(never)) => match never {},
        Err(Fault::Broken) => panic!("a built JSON value's nodes contradict their layout"),
    }
}

/// Whether `offset` lies on a UTF-8 boundary of a native arena's complete root
/// text, or `None` past its end, without rendering that text. Brackets,
/// separators, literals, digits and Base64 are ASCII, so only the one string
/// spelled around `offset`, if any, is walked; `None` too if its spelling
/// contradicts its span.
pub(crate) fn root_boundary(arena: &Arena, offset: usize) -> Option<bool> {
    if offset > arena.nodes.get(ROOT)?.span.end {
        return None;
    }
    // Spans start in preorder, so the last node starting at or before
    // `offset` spells it, unless it ends first and a container's punctuation
    // does.
    let id = arena
        .nodes
        .partition_point(|node| node.span.start <= offset)
        .checked_sub(1)?;
    let node = &arena.nodes[id];
    if offset >= node.span.end
        || !matches!(node.kind, Kind::String { .. })
        || arena.octets(id).is_some()
    {
        return Some(true);
    }
    let (mut skip, mut boundary) = (offset - node.span.start, None);
    let _ = scalar(arena, id, &mut |piece: &str| {
        if skip < piece.len() {
            boundary = Some(piece.is_char_boundary(skip));
            // Stop at the piece holding `offset`.
            return Err(());
        }
        skip -= piece.len();
        Ok(())
    });
    boundary
}

fn emit<E>(put: &mut impl FnMut(&str) -> Result<(), E>, text: &str) -> Result<(), Fault<E>> {
    put(text).map_err(Fault::Sink)
}

/// Spell one native scalar node.
fn scalar<E>(
    arena: &Arena,
    id: Id,
    put: &mut impl FnMut(&str) -> Result<(), E>,
) -> Result<(), Fault<E>> {
    let Some(node) = arena.nodes.get(id) else {
        return Err(Fault::Broken);
    };
    match node.kind {
        Kind::Null => emit(put, "null"),
        Kind::Bool(value) => emit(put, if value { "true" } else { "false" }),
        // A native number's raw text is its exact spelling.
        Kind::Number(_) => emit(put, arena.raw(id)),
        // Octets first: a binary string must never be asked for its text.
        Kind::String { .. } => match arena.octets(id) {
            Some(octets) => base64(octets, put),
            None => match arena.string(id) {
                Some(text) => escaped(text, put),
                None => Err(Fault::Broken),
            },
        },
        Kind::Array { .. } | Kind::Object { .. } => Err(Fault::Broken),
    }
}

/// Six-byte escapes of U+0000 to U+001F, with lowercase digits.
const CONTROL: [&str; 32] = [
    "\\u0000", "\\u0001", "\\u0002", "\\u0003", "\\u0004", "\\u0005", "\\u0006", "\\u0007",
    "\\u0008", "\\u0009", "\\u000a", "\\u000b", "\\u000c", "\\u000d", "\\u000e", "\\u000f",
    "\\u0010", "\\u0011", "\\u0012", "\\u0013", "\\u0014", "\\u0015", "\\u0016", "\\u0017",
    "\\u0018", "\\u0019", "\\u001a", "\\u001b", "\\u001c", "\\u001d", "\\u001e", "\\u001f",
];

/// A quoted string: controls as six-byte escapes, a quote or backslash after a
/// backslash, and every other scalar as itself, written in unescaped runs.
fn escaped<E>(text: &str, put: &mut impl FnMut(&str) -> Result<(), E>) -> Result<(), Fault<E>> {
    emit(put, "\"")?;
    let mut run = 0;
    for (at, byte) in text.bytes().enumerate() {
        let escape = match byte {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            0x00..=0x1f => CONTROL[usize::from(byte)],
            _ => continue,
        };
        // Both ends sit next to an ASCII byte, so on scalar boundaries.
        if run < at {
            emit(put, &text[run..at])?;
        }
        emit(put, escape)?;
        run = at + 1;
    }
    if run < text.len() {
        emit(put, &text[run..])?;
    }
    emit(put, "\"")
}

/// Octets encoded per piece: a multiple of three, so only the last is padded.
const BASE64_CHUNK: usize = 768;

/// Quoted standard padded Base64, encoded in bounded pieces on the stack.
fn base64<E>(octets: &[u8], put: &mut impl FnMut(&str) -> Result<(), E>) -> Result<(), Fault<E>> {
    #[cfg(test)]
    crate::probe::encoded();
    emit(put, "\"")?;
    let mut buffer = [0u8; BASE64_CHUNK / 3 * 4];
    for chunk in octets.chunks(BASE64_CHUNK) {
        let written = BASE64_STANDARD
            .encode_slice(chunk, &mut buffer)
            .map_err(|_| Fault::Broken)?;
        // The alphabet and padding are ASCII.
        let Some(Ok(text)) = buffer.get(..written).map(std::str::from_utf8) else {
            return Err(Fault::Broken);
        };
        emit(put, text)?;
    }
    emit(put, "\"")
}

impl JsonValue {
    /// This value's JSON text: the exact authored token of a parsed value,
    /// borrowed, or the compact serialization of a built value, owned. See
    /// [`JsonRef::export_json`].
    pub fn export_json(&self) -> Cow<'_, str> {
        self.view().export_json()
    }
    /// Stream [`Self::export_json`]'s text to `writer`. See
    /// [`JsonRef::write_json`].
    ///
    /// # Errors
    /// Returns the writer's error unchanged.
    pub fn write_json(&self, writer: &mut impl io::Write) -> io::Result<()> {
        self.view().write_json(writer)
    }
}
impl<'a> JsonRef<'a> {
    /// This value's JSON text, for the original lifetime. A parsed value
    /// borrows its exact authored token, excluding surrounding whitespace. A
    /// built value is serialized compactly, once: numbers exactly as held,
    /// binary strings as standard padded Base64, and other strings escaping
    /// only U+0000 to U+001F (as `\u00xx`), quote and backslash.
    ///
    /// # Panics
    /// Only if a built value's storage contradicts its own node layout.
    pub fn export_json(self) -> Cow<'a, str> {
        let arena: &'a Arena = self.owner;
        if let Some(token) = token(arena, self.id) {
            return Cow::Borrowed(token);
        }
        #[cfg(test)]
        crate::probe::exported();
        // A native span's length is the node's compact length.
        let capacity = arena.nodes.get(self.id).map_or(0, |node| node.span.len());
        let mut text = String::with_capacity(capacity);
        append(arena, self.id, &mut text);
        Cow::Owned(text)
    }
    /// Stream [`Self::export_json`]'s text to `writer` in bounded pieces,
    /// without buffering the whole text; partial and interrupted writes are
    /// retried. Nothing is flushed.
    ///
    /// # Errors
    /// Returns the writer's error unchanged, or [`io::ErrorKind::InvalidData`]
    /// if a built value's storage contradicts its own node layout. Text already
    /// written stays written.
    pub fn write_json(self, writer: &mut impl io::Write) -> io::Result<()> {
        if self.owner.is_native() {
            #[cfg(test)]
            crate::probe::exported();
        }
        render(self.owner, self.id, &mut |piece: &str| {
            writer.write_all(piece.as_bytes())
        })
        .map_err(|fault| match fault {
            Fault::Sink(error) => error,
            Fault::Broken => io::Error::new(
                io::ErrorKind::InvalidData,
                "a built JSON value's nodes contradict their layout",
            ),
        })
    }
}
