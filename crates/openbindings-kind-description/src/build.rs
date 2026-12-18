//! Typed construction of the carriers a kind writes. Each builder assembles the
//! carrier's JSON and admits it with the carrier's own `from_json`, so a built
//! carrier passes exactly the checks a decoded one does.
use crate::{
    CarrierError, CarrierErrorKind, CheckDescription, CheckRejection, InvokeDescription,
    KindDescription, KindSummary, PullDescription, SourceEntry,
};
use openbindings::{JsonLimits, JsonValue};
use std::fmt;

/// One carrier object assembled from typed fields, refused with
/// [`CarrierErrorKind::InputLimit`] once it passes its exact-JSON limits.
pub(crate) struct Assembly {
    text: String,
    limits: JsonLimits,
    over: bool,
}
impl Assembly {
    pub(crate) fn new() -> Self {
        Self::with_limits(JsonLimits::default())
    }
    pub(crate) fn with_limits(limits: JsonLimits) -> Self {
        Self {
            text: String::from("{"),
            limits,
            over: false,
        }
    }
    fn push(&mut self, part: &str) {
        if self.text.len().saturating_add(part.len()) > self.limits.max_bytes {
            self.over = true;
        }
        if !self.over {
            self.text.push_str(part);
        }
    }
    fn name(&mut self, name: &str) {
        if self.text.len() > 1 {
            self.push(",");
        }
        self.push("\"");
        self.push(name);
        self.push("\":");
    }
    /// A member whose value is already exact JSON.
    pub(crate) fn json(&mut self, name: &str, value: &JsonValue) {
        self.name(name);
        // Measure before exporting, so a value past the limit is never copied.
        if self.text.len().saturating_add(value.encoded_len()) > self.limits.max_bytes {
            self.over = true;
        }
        if !self.over {
            self.push(&value.text());
        }
    }
    pub(crate) fn string(&mut self, name: &str, value: &str) {
        match JsonValue::string_with_limits(value, self.limits) {
            Ok(value) => self.json(name, &value),
            Err(_) => self.over = true,
        }
    }
    pub(crate) fn boolean(&mut self, name: &str, value: bool) {
        self.name(name);
        self.push(if value { "true" } else { "false" });
    }
    pub(crate) fn strings(&mut self, name: &str, values: &[String]) {
        self.name(name);
        self.push("[");
        for (index, value) in values.iter().enumerate() {
            if index != 0 {
                self.push(",");
            }
            match JsonValue::string(value) {
                Ok(value) => self.push(&value.text()),
                Err(_) => self.over = true,
            }
        }
        self.push("]");
    }
    pub(crate) fn finish(mut self) -> Result<JsonValue, CarrierError> {
        self.push("}");
        if self.over {
            return Err(CarrierErrorKind::InputLimit.into());
        }
        JsonValue::parse_owned_with_limits(self.text.into_bytes(), self.limits)
            .map_err(|_| CarrierErrorKind::InputLimit.into())
    }
}

/// Builds a [`KindSummary`]; start with [`KindSummary::builder`].
#[derive(Clone)]
#[must_use]
pub struct KindSummaryBuilder {
    kind: String,
    description: Option<String>,
    supports: Vec<String>,
}
impl fmt::Debug for KindSummaryBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KindSummaryBuilder").finish_non_exhaustive()
    }
}
impl KindSummaryBuilder {
    /// A short description of the kind.
    pub fn description(mut self, text: impl Into<String>) -> Self {
        self.description = Some(text.into());
        self
    }
    /// Claim these operation keys under the kind, after any already claimed.
    pub fn supports<S: Into<String>>(mut self, keys: impl IntoIterator<Item = S>) -> Self {
        self.supports.extend(keys.into_iter().map(Into::into));
        self
    }
    /// Admit the summary as [`KindSummary::from_json`] would.
    ///
    /// # Errors
    /// Refuses an empty kind or claim, a repeated claim, or a summary beyond the
    /// default exact-JSON admission limits.
    pub fn build(self) -> Result<KindSummary, CarrierError> {
        let mut carrier = Assembly::new();
        carrier.string("kind", &self.kind);
        if let Some(description) = &self.description {
            carrier.string("description", description);
        }
        carrier.strings("supports", &self.supports);
        KindSummary::from_json(carrier.finish()?)
    }
}
impl KindSummary {
    /// Start a summary of `kind`. It claims no operation until
    /// [`KindSummaryBuilder::supports`] adds some.
    ///
    /// ```
    /// use openbindings_kind_description::{KindSummary, CHECK_SOURCE};
    /// let summary = KindSummary::builder("example.memory@1")
    ///     .description("Values kept in memory.")
    ///     .supports([CHECK_SOURCE])
    ///     .build()?;
    /// assert_eq!(summary.supports().next().unwrap().as_str().as_deref(), Some(CHECK_SOURCE));
    /// # Ok::<(), openbindings_kind_description::CarrierError>(())
    /// ```
    pub fn builder(kind: impl Into<String>) -> KindSummaryBuilder {
        KindSummaryBuilder {
            kind: kind.into(),
            description: None,
            supports: Vec::new(),
        }
    }
}

/// Builds a [`KindDescription`]; start with [`KindDescription::builder`].
#[derive(Clone)]
#[must_use]
pub struct KindDescriptionBuilder {
    kind: String,
    description: String,
    supports: Vec<String>,
    check: Option<CheckDescription>,
    pull: Option<PullDescription>,
    invoke: Option<InvokeDescription>,
    source_data: Option<JsonValue>,
    binding_data: Option<JsonValue>,
}
impl fmt::Debug for KindDescriptionBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KindDescriptionBuilder")
            .finish_non_exhaustive()
    }
}
impl KindDescriptionBuilder {
    /// Claim these operation keys under the kind, after any already claimed. A
    /// claim of `checkSource`, `pullSource` or `invokeBinding` needs its disclosure.
    pub fn supports<S: Into<String>>(mut self, keys: impl IntoIterator<Item = S>) -> Self {
        self.supports.extend(keys.into_iter().map(Into::into));
        self
    }
    /// Disclose what checking a source does.
    pub fn check(mut self, disclosure: CheckDescription) -> Self {
        self.check = Some(disclosure);
        self
    }
    /// Disclose what pulling a source does.
    pub fn pull(mut self, disclosure: PullDescription) -> Self {
        self.pull = Some(disclosure);
        self
    }
    /// Disclose what invoking a binding does.
    pub fn invoke(mut self, disclosure: InvokeDescription) -> Self {
        self.invoke = Some(disclosure);
        self
    }
    /// The schema of the kind's source data, in object or boolean form.
    pub fn source_data(mut self, schema: JsonValue) -> Self {
        self.source_data = Some(schema);
        self
    }
    /// The schema of the kind's binding data, in object or boolean form.
    pub fn binding_data(mut self, schema: JsonValue) -> Self {
        self.binding_data = Some(schema);
        self
    }
    /// Admit the description as [`KindDescription::from_json`] would.
    ///
    /// # Errors
    /// Refuses an empty kind, description or claim, a repeated claim, a data schema
    /// that is neither an object nor a boolean, a disclosure without its claim or a
    /// claim without its disclosure, or a description beyond the default exact-JSON
    /// admission limits.
    pub fn build(self) -> Result<KindDescription, CarrierError> {
        let mut carrier = Assembly::new();
        carrier.string("kind", &self.kind);
        carrier.string("description", &self.description);
        carrier.strings("supports", &self.supports);
        if let Some(check) = &self.check {
            carrier.json("check", check.value().value());
        }
        if let Some(pull) = &self.pull {
            carrier.json("pull", pull.value().value());
        }
        if let Some(invoke) = &self.invoke {
            carrier.json("invoke", invoke.value().value());
        }
        if let Some(schema) = &self.source_data {
            carrier.json("sourceData", schema);
        }
        if let Some(schema) = &self.binding_data {
            carrier.json("bindingData", schema);
        }
        KindDescription::from_json(carrier.finish()?)
    }
}
impl KindDescription {
    /// Start a description of `kind`. Every claim and disclosure is added
    /// explicitly; [`KindDescriptionBuilder::build`] checks that they agree.
    ///
    /// ```
    /// use openbindings_kind_description::{KindDescription, PullDescription};
    /// let pull_source = "openbindings.source-puller.pullSource";
    /// let description = KindDescription::builder("example.memory@1", "Values kept in memory.")
    ///     .supports([pull_source])
    ///     .pull(PullDescription::new("Lists the values; it executes nothing.", false)?)
    ///     .build()?;
    /// assert!(!description.pull().unwrap().executes());
    /// # Ok::<(), openbindings_kind_description::CarrierError>(())
    /// ```
    pub fn builder(
        kind: impl Into<String>,
        description: impl Into<String>,
    ) -> KindDescriptionBuilder {
        KindDescriptionBuilder {
            kind: kind.into(),
            description: description.into(),
            supports: Vec::new(),
            check: None,
            pull: None,
            invoke: None,
            source_data: None,
            binding_data: None,
        }
    }
}

macro_rules! disclosure_constructor {
    ($name:ident, $what:literal) => {
        impl $name {
            #[doc = concat!("Disclose what ", $what, " does, and whether it executes something the source names.")]
            ///
            /// # Errors
            /// Refuses an empty description, or one beyond the default exact-JSON
            /// admission limits.
            pub fn new(description: impl Into<String>, executes: bool) -> Result<Self, CarrierError> {
                let mut carrier = Assembly::new();
                carrier.string("description", &description.into());
                carrier.boolean("executes", executes);
                Self::from_json(carrier.finish()?)
            }
        }
    };
}
disclosure_constructor!(CheckDescription, "checking a source");
disclosure_constructor!(PullDescription, "pulling a source");
disclosure_constructor!(InvokeDescription, "invoking a binding");

impl SourceEntry {
    /// The source entry a kind stands behind: its kind and exact data, absent data
    /// remaining distinct from JSON null.
    ///
    /// # Errors
    /// Refuses an empty kind, or an entry beyond the default exact-JSON admission
    /// limits.
    pub fn new(kind: impl Into<String>, data: Option<JsonValue>) -> Result<Self, CarrierError> {
        Self::new_with_limits(kind, data, JsonLimits::default())
    }
    /// Build a source entry under explicit exact-JSON admission limits.
    ///
    /// # Errors
    /// Refuses an empty kind or an entry beyond the supplied limits.
    pub fn new_with_limits(
        kind: impl Into<String>,
        data: Option<JsonValue>,
        limits: JsonLimits,
    ) -> Result<Self, CarrierError> {
        let mut carrier = Assembly::with_limits(limits);
        carrier.string("kind", &kind.into());
        if let Some(data) = &data {
            carrier.json("data", data);
        }
        Self::from_json(carrier.finish()?)
    }
}
impl CheckRejection {
    /// A kind's rejection of a proposed source: its code, a message for the person
    /// checking the entry, and optional exact data.
    ///
    /// # Errors
    /// Refuses an empty code or message or a rejection beyond the default
    /// exact-JSON admission limits.
    pub fn new(
        code: impl Into<String>,
        message: impl Into<String>,
        data: Option<JsonValue>,
    ) -> Result<Self, CarrierError> {
        let mut carrier = Assembly::new();
        carrier.string("code", &code.into());
        carrier.string("message", &message.into());
        if let Some(data) = &data {
            carrier.json("data", data);
        }
        let mut answer = Assembly::new();
        answer.json("rejection", &carrier.finish()?);
        Self::from_json(answer.finish()?)
    }
}
