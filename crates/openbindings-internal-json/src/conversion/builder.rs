//! Checked result events for a native value producer. The arena only receives
//! well-ordered internal tokens. A failed producer cannot publish a prefix.
#![allow(missing_docs)]
use super::{State, ValueConversionError as Error, ValueConversionErrorKind as Kind};
use crate::{JsonKind, JsonLimits, JsonRef, JsonValue, backend};
use serde::Serializer;

enum Frame {
    Array { first: bool },
    Object { first: bool, needs_value: bool },
}

pub struct NativeBuilder {
    state: State,
    stack: Vec<Frame>,
    start: usize,
}

impl NativeBuilder {
    /// One open container's frame on the builder's stack, for reservations.
    pub(crate) const FRAME: usize = size_of::<Frame>();
    pub fn new(limits: JsonLimits) -> Self {
        Self {
            start: 0,
            state: State::native(limits),
            stack: Vec::new(),
        }
    }
    /// Checked event producers can use the document depth limit when they
    /// traverse iteratively. Recursive Serde conversion keeps its own ceiling.
    pub fn for_iterative_events(limits: JsonLimits) -> Self {
        Self {
            start: 0,
            state: State::native_events(limits),
            stack: Vec::new(),
        }
    }
    // A checked serializer can already own the parent state. Give this
    // subtree one root slot. Reuse the parent arena, budget and error latch.
    pub(super) fn append(state: &mut State, value: &JsonValue) -> Result<(), Error> {
        if value.has_duplicate_names() {
            return Err(state.fail(Kind::DuplicateKey, "exact JSON contains duplicate members"));
        }
        let mut stream = Self {
            start: state.nodes,
            stack: Vec::new(),
            state: std::mem::replace(state, State::empty(state.limits)),
        };
        let result = stream.copy(value.view());
        *state = stream.state;
        result
    }
    fn malformed(&mut self) -> Error {
        self.state
            .fail(Kind::Serialization, "invalid order of result events")
    }
    fn value(&mut self) -> Result<(), Error> {
        self.state.guard()?;
        match self.stack.last_mut() {
            None if self.state.nodes == self.start => {}
            Some(Frame::Array { first }) => {
                if !std::mem::take(first) {
                    self.state.write(b",")?;
                }
            }
            Some(Frame::Object { needs_value, .. }) if *needs_value => *needs_value = false,
            _ => return Err(self.malformed()),
        }
        Ok(())
    }
    pub fn begin_object(&mut self) -> Result<(), Error> {
        self.value()?;
        self.state.begin(true)?;
        self.stack.push(Frame::Object {
            first: true,
            needs_value: false,
        });
        Ok(())
    }
    pub fn begin_array(&mut self) -> Result<(), Error> {
        self.value()?;
        self.state.begin(false)?;
        self.stack.push(Frame::Array { first: true });
        Ok(())
    }
    pub fn key(&mut self, name: &str) -> Result<(), Error> {
        self.state.guard()?;
        let Some(Frame::Object { first, needs_value }) = self.stack.last_mut() else {
            return Err(self.malformed());
        };
        if *needs_value {
            return Err(self.malformed());
        }
        *needs_value = true;
        if !std::mem::take(first) {
            self.state.write(b",")?;
        }
        self.state.node()?;
        self.state.string(name)?;
        self.state.write(b":")
    }
    pub fn end(&mut self) -> Result<(), Error> {
        self.state.guard()?;
        let close = match self.stack.pop() {
            Some(Frame::Array { .. }) => b"]",
            Some(Frame::Object {
                needs_value: false, ..
            }) => b"}",
            _ => return Err(self.malformed()),
        };
        self.state.depth -= 1;
        self.state.write(close)
    }
    pub fn number(&mut self, number: &str) -> Result<(), Error> {
        self.value()?;
        self.state.node()?;
        if number.len()
            > self
                .state
                .limits
                .max_bytes
                .saturating_sub(self.state.size())
        {
            return Err(self.state.byte_limit());
        }
        let native = self.state.native.as_mut().unwrap();
        let Some(shape) = native.scan(number) else {
            return Err(self.state.fail(Kind::Serialization, "invalid exact number"));
        };
        native.number(number, shape);
        Ok(())
    }
    pub fn bytes(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.value()?;
        (&mut self.state).serialize_bytes(bytes)
    }
    pub fn string(&mut self, text: &str) -> Result<(), Error> {
        self.value()?;
        (&mut self.state).serialize_str(text)
    }
    pub fn boolean(&mut self, value: bool) -> Result<(), Error> {
        self.value()?;
        (&mut self.state).serialize_bool(value)
    }
    pub fn null(&mut self) -> Result<(), Error> {
        self.value()?;
        (&mut self.state).serialize_unit()
    }
    fn text<'a>(&mut self, v: JsonRef<'a>) -> Result<std::borrow::Cow<'a, str>, Error> {
        v.as_str().ok_or_else(|| {
            self.state.fail(
                Kind::UnsupportedRepresentation,
                "a native result string contains an unpaired surrogate",
            )
        })
    }
    pub fn copy(&mut self, root: JsonRef<'_>) -> Result<(), Error> {
        self.copy_while(root, || true)
    }
    // Iterate by occurrence, never re-resolve names or retain an unbounded worklist.
    pub fn copy_while(
        &mut self,
        root: JsonRef<'_>,
        mut proceed: impl FnMut() -> bool,
    ) -> Result<(), Error> {
        let mut parents = Vec::new();
        let mut node = root;
        loop {
            self.state.guard()?;
            if !proceed() {
                return Err(self.state.fail(Kind::Limit, "result copy interrupted"));
            }
            match node.kind() {
                JsonKind::Null => self.null()?,
                JsonKind::Boolean => self.boolean(node.as_bool().unwrap())?,
                JsonKind::Number => {
                    self.value()?;
                    self.state.node()?;
                    if let Some((neg, n)) = node.integer_parts() {
                        if !self.state.native.as_mut().unwrap().integer(
                            neg,
                            n,
                            self.state.limits.max_bytes,
                        ) {
                            return Err(self.state.byte_limit());
                        }
                    } else {
                        let text = node.number_text().unwrap();
                        if text.len()
                            > self
                                .state
                                .limits
                                .max_bytes
                                .saturating_sub(self.state.size())
                        {
                            return Err(self.state.byte_limit());
                        }
                        self.state
                            .native
                            .as_mut()
                            .unwrap()
                            .number(text, backend::numeral(node).unwrap());
                    }
                }
                JsonKind::String if node.native_octets().is_some() => {
                    self.value()?;
                    self.state.node()?;
                    if !self
                        .state
                        .native
                        .as_mut()
                        .unwrap()
                        .share_bytes(node, self.state.limits.max_bytes)
                    {
                        return Err(self.state.byte_limit());
                    }
                }
                JsonKind::String => {
                    let s = self.text(node)?;
                    self.string(&s)?;
                }
                JsonKind::Array => {
                    self.begin_array()?;
                    parents.push((node, 0));
                }
                JsonKind::Object => {
                    self.begin_object()?;
                    parents.push((node, 0));
                }
            }
            loop {
                let Some((parent, i)) = parents.last_mut() else {
                    return Ok(());
                };
                if let Some(child) = parent.element(*i) {
                    node = child;
                } else if let Some(m) = backend::member_at(*parent, *i) {
                    let name = self.text(m.name)?;
                    self.key(&name)?;
                    node = m.value;
                } else {
                    self.end()?;
                    parents.pop();
                    continue;
                }
                *i += 1;
                break;
            }
        }
    }
    pub fn finish(mut self) -> Result<JsonValue, Error> {
        self.state.guard()?;
        if !self.stack.is_empty() || self.state.nodes == 0 {
            return Err(self.malformed());
        }
        let result = self.state.finish_native()?;
        if result.has_duplicate_names() {
            return Err(Error::new(Kind::DuplicateKey, "duplicate member in result"));
        }
        Ok(result)
    }
}

impl std::fmt::Debug for NativeBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeBuilder").finish_non_exhaustive()
    }
}
