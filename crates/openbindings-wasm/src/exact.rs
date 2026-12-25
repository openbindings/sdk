//! Private metadata encoding for JavaScript's exact UTF-16 pointers.
//! Ordinary Rust serialization deliberately replaces unpaired pointer units.
use openbindings::*;
use serde::{Serialize, Serializer, ser::SerializeMap};
use serde_json::value::RawValue;

// Borrow metadata into the enclosing serializer. Only an unpaired pointer
// needs a raw JSON token; records and arrays never build intermediate text.
pub(super) fn json<T: Exact + ?Sized>(value: &T) -> Json<'_, T> {
    Json(value)
}

pub(super) struct Json<'a, T: ?Sized>(&'a T);
impl<T: Exact + ?Sized> Serialize for Json<'_, T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.exact(serializer)
    }
}
pub(super) trait Exact {
    fn exact<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error>;
}
impl<T: Exact + ?Sized> Exact for &T {
    fn exact<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (*self).exact(serializer)
    }
}
impl<T: Exact> Exact for Option<T> {
    fn exact<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.as_ref().map(json).serialize(serializer)
    }
}
impl<T: Exact> Exact for Vec<T> {
    fn exact<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter().map(json))
    }
}
impl Exact for Pointer {
    fn exact<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if let Some(text) = self.as_str() {
            return serializer.serialize_str(text);
        }
        RawValue::from_string(self.to_exact_json())
            .expect("exact pointer is JSON")
            .serialize(serializer)
    }
}

macro_rules! fields {
    ($serializer:ident; $($key:literal: $value:expr),* $(,)?) => {{
        let mut map = $serializer.serialize_map(None)?;
        $(map.serialize_entry($key, &$value)?;)*
        map.end()
    }};
}
macro_rules! record {
    ($kind:ty, $v:ident, {$($key:literal: $field:expr),* $(,)?}) => {
        impl Exact for $kind {
            fn exact<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let $v = self;
                fields!(serializer; $($key: $field),*)
            }
        }
    };
}
record!(SourceLocation, v, {
    "pointer": json(&v.pointer), "byte_offset": v.byte_offset,
    "line": v.line, "byte_column": v.byte_column,
});
record!(SchemaOrigin, v, {
    "retrieval_uri": &v.retrieval_uri, "pointer": json(&v.pointer),
});
impl Exact for Finding {
    fn exact<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(serde::Serialize)]
        struct Fields<'a> {
            rule: &'a str,
            status: RuleStatus,
            code: &'a str,
            location: Json<'a, Option<SourceLocation>>,
            message: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            keyword: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            schema: Option<Json<'a, SchemaOrigin>>,
            #[serde(skip_serializing_if = "Option::is_none")]
            details: Option<Json<'a, ValueProblemDetails>>,
        }
        Fields {
            rule: self.rule,
            status: self.status,
            code: self.code,
            location: json(&self.location),
            message: &self.message,
            keyword: self.keyword,
            schema: self.schema.as_ref().map(json),
            details: self.details.as_ref().map(json),
        }
        .serialize(serializer)
    }
}
record!(ValidationReport, v, {
    "release": v.release, "revision": v.revision, "conclusion": v.conclusion,
    "rules": &v.rules, "complete": v.complete, "contradiction": v.contradiction,
    "observations": json(&v.observations), "findings": json(&v.findings),
    "findings_truncated": v.findings_truncated,
});
record!(ReferenceRefusal, v, {
    "reason": &v.reason, "code": &v.code, "message": &v.message,
    "location": json(&v.location),
});
record!(Reference, v, {
    "location": json(&v.location), "resource_root": json(&v.resource_root), "keyword": &v.keyword,
    "spelling": &v.spelling, "resolution": json(&v.resolution),
});
impl Exact for ReferenceReport {
    fn exact<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Complete { references } => fields!(serializer;
                "complete": true, "references": json(references),
            ),
            Self::Incomplete {
                retained,
                limitation,
            } => fields!(serializer;
                "complete": false, "retained": json(retained), "limitation": json(limitation),
            ),
        }
    }
}
record!(NoVerdict, v, {
    "reason": v.reason, "code": &v.code, "message": &v.message,
    "location": json(&v.location),
});
record!(UndefinedResult, v, {
    "code": &v.code, "message": &v.message, "location": json(&v.location),
});
impl Exact for ReferenceResolution {
    fn exact<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Located {
                target,
                dynamic_lookup,
            } => fields!(serializer;
                "status": "located", "target": json(target), "dynamic_lookup": dynamic_lookup,
            ),
            Self::Unresolved { detail } => {
                fields!(serializer; "status": "unresolved", "detail": json(detail))
            }
        }
    }
}
impl Exact for PreparationFailure {
    fn exact<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(serde::Serialize)]
        struct Fields<'a> {
            #[serde(flatten)]
            kind: &'a PreparationFailureKind,
            origin: Json<'a, Option<SchemaOrigin>>,
        }
        Fields {
            kind: &self.kind,
            origin: json(&self.origin),
        }
        .serialize(serializer)
    }
}
impl Exact for ValueProblem {
    fn exact<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(serde::Serialize)]
        struct Fields<'a> {
            instance: Json<'a, Pointer>,
            schema: Json<'a, SchemaOrigin>,
            code: &'a str,
            message: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            details: Option<Json<'a, ValueProblemDetails>>,
        }
        Fields {
            instance: json(&self.instance),
            schema: json(&self.schema),
            code: &self.code,
            message: &self.message,
            details: self.details.as_ref().map(json),
        }
        .serialize(serializer)
    }
}
impl Exact for ValueProblemDetails {
    fn exact<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            // Nested problems carry pointers of their own.
            Self::Alternatives { problems } => fields!(serializer;
                "kind": "alternatives", "problems": json(problems),
            ),
            // Facts already contain exact scalar strings, including original
            // JSON tokens. Serialize them as strings, never as parsed numbers
            // or enum values; only pointer fields need UTF-16 encoding.
            _ => self.serialize(serializer),
        }
    }
}
impl Exact for ValueOutcome {
    fn exact<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Satisfies => fields!(serializer; "status": "satisfies"),
            Self::Fails {
                message,
                problems,
                problems_complete,
            } => fields!(serializer;
                "status": "fails", "message": message, "problems": json(problems),
                "problems_complete": problems_complete,
            ),
            Self::Undefined { detail } => {
                fields!(serializer; "status": "undefined", "detail": json(detail))
            }
            Self::NoVerdict { detail } => {
                fields!(serializer; "status": "no-verdict", "detail": json(detail))
            }
        }
    }
}

record!(native_references::Report, v, {
    "conclusion": v.conclusion, "rules": &v.rules, "complete": v.complete,
    "contradiction": v.contradiction, "findings": json(&v.findings),
    "findings_truncated": v.findings_truncated,
});
record!(native_references::Finding, v, {
    "rule": v.rule, "status": v.status, "code": v.code,
    "message": &v.message, "uri": &v.uri, "location": json(&v.location),
    "keyword": v.keyword, "schema": json(&v.schema), "details": json(&v.details),
});

#[cfg(test)]
mod tests {
    use super::super::encoded;
    use super::*;

    fn agrees(value: &(impl Exact + serde::Serialize)) {
        assert_eq!(encoded(json(value)), serde_json::to_string(value).unwrap());
    }

    #[test]
    fn pointer_tokens_keep_controls_pairs_and_unpaired_units() {
        let value = JsonValue::parse(r#"{"a/~\"\n😀\ud800\udc00\ud800x\udc00":0}"#).unwrap();
        let member = value.at("").unwrap().members().unwrap().next().unwrap();
        assert_eq!(
            encoded(json(&member.value.location().pointer)),
            r#""/a~1~0\"\n😀𐀀\ud800x\udc00""#,
        );
        agrees(&Pointer::from_utf16(&[b'/' as u16, 0, 8, 9, 10, 12, 13, 31]).unwrap());
    }

    #[test]
    fn every_record_matches_serde_with_populated_optional_fields() {
        let value = JsonValue::parse(r#"{"a/~\"\n😀":1}"#).unwrap();
        let location = value.get("a/~\"\n😀").unwrap().location();
        agrees(&location.pointer);
        agrees(&location);
        let origin = SchemaOrigin::new(
            Some("https://example.test/schema".into()),
            location.pointer.clone().unwrap(),
        );
        agrees(&origin);

        let mut report = validate_document(r#"{"openbindings":"0.2.0","operations":[]}"#)
            .unwrap()
            .report()
            .clone();
        assert!(!report.findings.is_empty());
        report.findings[0].location = Some(location);
        agrees(&report.findings[0]);
        agrees(&report);
        for text in [
            "{}",
            r#"{"openbindings":"0.2.0","operations":{"op":{"input":null}}}"#,
            r#"{"openbindings":"0.2.0","operations":{"op":{"$ref":"urn:missing"}}}"#,
            "[0,]",
        ] {
            let validation = validate_document(text).unwrap();
            for finding in &validation.report().findings {
                agrees(finding);
            }
            agrees(validation.report());
        }

        let document = Document::parse(r#"{"openbindings":"0.2.0","operations":{"op":{"input":{"$ref":"https://example.test/missing"}}}}"#).unwrap();
        let report = document.references();
        agrees(&report);
        let ReferenceReport::Complete { mut references } = report else {
            panic!("complete")
        };
        let ReferenceResolution::Unresolved { detail } = &references[0].resolution else {
            panic!("missing resource")
        };
        assert!(detail.location.is_some());
        assert!(detail.resource_uri().is_some());
        agrees(detail);
        agrees(&references[0]);
        agrees(&references[0].resolution);
        agrees(&ReferenceReport::Incomplete {
            retained: references.clone(),
            limitation: detail.clone(),
        });
        references[0].resolution = ReferenceResolution::Located {
            target: origin.clone(),
            dynamic_lookup: true,
        };
        agrees(&references[0].resolution);
        agrees(&references[0]);

        let refusal = NoVerdict::new(NoVerdictReason::LimitExceeded, "limit", "bounded work")
            .with_location(origin.clone());
        let undefined =
            UndefinedResult::new("undefined", "undefined assertion").with_location(origin.clone());
        agrees(&refusal);
        agrees(&undefined);
        for kind in [
            PreparationFailureKind::Resolution {
                cause: ResolutionFailureKind::InvalidExternalSchema,
            },
            PreparationFailureKind::UnsupportedCapability {
                capability: "capability".into(),
            },
            PreparationFailureKind::LimitExceeded {
                resource: "work".into(),
            },
            PreparationFailureKind::Cancelled,
            PreparationFailureKind::InvalidExternalSchema,
            PreparationFailureKind::Implementation {
                message: "implementation".into(),
            },
        ] {
            agrees(&PreparationFailure::new(kind).with_origin(origin.clone()));
        }
        let mut problem = ValueProblem::new(
            "/instance".parse().unwrap(),
            origin,
            "type",
            "assertion failed",
        );
        agrees(&problem);
        assert!(!encoded(json(&problem)).contains("\"details\""));
        for details in [
            ValueProblemDetails::Type {
                expected: vec!["integer".into(), "null".into()],
            },
            ValueProblemDetails::Required {
                member: "a/\"\n😀".into(),
            },
            ValueProblemDetails::NumericBound {
                bound: "1E+1000".into(),
            },
            ValueProblemDetails::SizeBound {
                bound: "2.00e+0".into(),
            },
            ValueProblemDetails::Enum {
                choices: vec![
                    "null".into(),
                    r#"{ "a": 1E+400 }"#.into(),
                    r#""\ud800""#.into(),
                    "-0.00".into(),
                    "9007199254740993".into(),
                ],
            },
            ValueProblemDetails::Alternatives {
                problems: vec![
                    vec![problem.clone().with_details(ValueProblemDetails::Matched {
                        alternatives: vec![0, 2],
                    })],
                    Vec::new(),
                ],
            },
            ValueProblemDetails::Matched {
                alternatives: vec![1, 3],
            },
        ] {
            problem.details = Some(details);
            agrees(&problem);
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&encoded(json(&problem))).unwrap()["details"],
                serde_json::to_value(&problem.details).unwrap(),
            );
            agrees(&ValueOutcome::Fails {
                message: "failure".into(),
                problems: vec![problem.clone()],
                problems_complete: true,
            });
        }
        // A nested problem's pointers keep their unpaired units, as the
        // outcome's own problems do; ordinary serialization replaces them.
        let value = JsonValue::parse(r#"{"\ud800":0}"#).unwrap();
        let member = value.at("").unwrap().members().unwrap().next().unwrap();
        let unpaired = member.value.location().pointer.unwrap();
        let mut nested = problem.clone();
        nested.instance = unpaired.clone();
        nested.schema.pointer = unpaired;
        nested.details = None;
        problem.details = Some(ValueProblemDetails::Alternatives {
            problems: vec![vec![nested]],
        });
        let exact = encoded(json(&problem));
        assert_eq!(exact.matches(r#""/\ud800""#).count(), 2, "{exact}");
        assert_ne!(exact, serde_json::to_string(&problem).unwrap());
        agrees(&ValueOutcome::Satisfies);
        agrees(&ValueOutcome::Undefined { detail: undefined });
        agrees(&ValueOutcome::NoVerdict { detail: refusal });
    }
}
