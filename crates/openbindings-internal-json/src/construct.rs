//! Prototype checked projection of ordinary native arrays, structs, strings,
//! options, integer and binary values. Never consult raw document text.
use crate::{JsonKind, JsonRef, JsonValue, backend};
use serde::de::{
    self, DeserializeOwned, IntoDeserializer, Visitor,
    value::{Error, MapDeserializer, SeqDeserializer},
};

#[derive(Clone, Copy)]
struct Item<'a>(JsonRef<'a>);
impl<'de> IntoDeserializer<'de, Error> for Item<'de> {
    type Deserializer = Self;
    fn into_deserializer(self) -> Self {
        self
    }
}
macro_rules! integer_destinations {
    ($($method:ident),*) => {$(
        fn $method<V: Visitor<'de>>(self,v:V) -> Result<V::Value,Error> {
            self.integer(v)
        }
    )*};
}
impl<'de> Item<'de> {
    fn integer<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        let item = self.0;
        if item.kind() != JsonKind::Number {
            return Err(de::Error::custom("integer required"));
        }
        let (negative, n) = if let Some(parts) = item.integer_parts() {
            parts
        } else {
            // An exact token from a computation or a parsed document can
            // represent an integer even when it has a decimal exponent.
            let digits = item
                .as_number()
                .unwrap()
                .canonical_text(40)
                .ok_or_else(|| de::Error::custom("integer outside native range"))?;
            if digits.starts_with('-') {
                let n = digits
                    .parse::<i128>()
                    .map_err(|_| de::Error::custom("expected exact signed integer"))?;
                (true, n.unsigned_abs())
            } else {
                let n = digits
                    .parse::<u128>()
                    .map_err(|_| de::Error::custom("expected exact unsigned integer"))?;
                (false, n)
            }
        };
        if negative {
            let i = n.wrapping_neg() as i128;
            if let Ok(x) = i64::try_from(i) {
                v.visit_i64(x)
            } else {
                v.visit_i128(i)
            }
        } else if let Ok(x) = u64::try_from(n) {
            v.visit_u64(x)
        } else {
            v.visit_u128(n)
        }
    }
    // Members in source order, for a destination that chose the map shape.
    fn object<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        use serde::Deserializer as _;
        MapDeserializer::new(
            self.0
                .members()
                .unwrap()
                .map(|m| (Item(m.name), Item(m.value))),
        )
        .deserialize_any(v)
    }
    // serde_json's Value, Number and RawValue visitors (and Serde buffers
    // replayed into them) read a member with a private name as an instruction
    // to reparse its value, so an inferred shape would not be this object.
    fn has_private_member(self) -> bool {
        self.0.members().unwrap().any(|m| {
            m.name
                .as_str()
                .is_some_and(|n| n.starts_with(SERDE_JSON_PRIVATE))
        })
    }
}
const SERDE_JSON_PRIVATE: &str = "$serde_json::private::";
impl<'de> de::Deserializer<'de> for Item<'de> {
    type Error = Error;
    fn deserialize_any<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        let item = self.0;
        match item.kind() {
            JsonKind::Null => v.visit_unit(),
            JsonKind::Boolean => v.visit_bool(item.as_bool().unwrap()),
            // Serde untagged/flatten buffering replays visit_u64 as an
            // unchecked float cast. A destination must request the numeric
            // type directly for this profile to guarantee checked conversion.
            JsonKind::Number => Err(de::Error::custom("explicit numeric destination required")),
            JsonKind::String => match item.as_str() {
                Some(std::borrow::Cow::Borrowed(s)) => v.visit_borrowed_str(s),
                Some(std::borrow::Cow::Owned(s)) => v.visit_string(s),
                None => Err(de::Error::custom("non-scalar string")),
            },
            JsonKind::Array => {
                SeqDeserializer::new(item.elements().unwrap().map(Item)).deserialize_any(v)
            }
            // Directly requested maps and structs take `object` below and
            // keep these names as ordinary keys.
            JsonKind::Object if self.has_private_member() => Err(de::Error::custom(
                "object with a private serde_json member name requires a map or struct destination",
            )),
            JsonKind::Object => self.object(v),
        }
    }
    fn deserialize_map<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        if self.0.kind() == JsonKind::Object {
            self.object(v)
        } else {
            self.deserialize_any(v)
        }
    }
    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        v: V,
    ) -> Result<V::Value, Error> {
        self.deserialize_map(v)
    }
    fn deserialize_option<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        if self.0.kind() == JsonKind::Null {
            v.visit_none()
        } else {
            v.visit_some(self)
        }
    }
    fn deserialize_byte_buf<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        self.deserialize_bytes(v)
    }
    fn deserialize_bytes<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        v.visit_borrowed_bytes(
            self.0
                .native_octets()
                .ok_or_else(|| de::Error::custom("native octets required"))?,
        )
    }
    fn deserialize_ignored_any<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        v.visit_unit()
    }
    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        v: V,
    ) -> Result<V::Value, Error> {
        // serde_json's RawValue (behind a JsonValue field) wants document text
        // and accepts a marker map whose string member it reparses. An ordinary
        // object spelled like that marker would become another value: refuse.
        if name.starts_with("$serde_json::private::") {
            return Err(de::Error::custom(
                "unsupported private serde_json deserialization protocol",
            ));
        }
        // The inner type requests its own destination, so integers, floats
        // and octets keep their checked paths.
        v.visit_newtype_struct(self)
    }
    fn deserialize_f32<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        let n: f32 = self
            .0
            .number_text()
            .and_then(|t| t.parse().ok())
            .ok_or_else(|| de::Error::custom("expected number"))?;
        if !n.is_finite() {
            return Err(de::Error::custom("float outside finite range"));
        }
        self.check_decimal(zmij::Buffer::new().format_finite(n))?;
        v.visit_f32(n)
    }
    fn deserialize_f64<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        let n: f64 = self
            .0
            .number_text()
            .and_then(|t| t.parse().ok())
            .ok_or_else(|| de::Error::custom("expected number"))?;
        if !n.is_finite() {
            return Err(de::Error::custom("float outside finite range"));
        }
        self.check_decimal(zmij::Buffer::new().format_finite(n))?;
        v.visit_f64(n)
    }
    integer_destinations!(
        deserialize_i8,
        deserialize_i16,
        deserialize_i32,
        deserialize_i64,
        deserialize_i128,
        deserialize_u8,
        deserialize_u16,
        deserialize_u32,
        deserialize_u64,
        deserialize_u128
    );
    serde::forward_to_deserialize_any! {bool char str string unit unit_struct seq tuple tuple_struct enum identifier}
}
impl Item<'_> {
    // Permit a finite typed destination only if its shortest emitted decimal
    // denotes the same logical JSON number. Do not round an arbitrary token
    // into a nearby value. The original token in the arena remains untouched.
    fn check_decimal(self, digits: &str) -> Result<(), Error> {
        if crate::decimal::Decimal::parse(digits)
            != crate::decimal::Decimal::parse(self.0.number_text().unwrap())
        {
            return Err(de::Error::custom(
                "numeric conversion would change the decimal value",
            ));
        }
        Ok(())
    }
}
impl JsonValue {
    /// Checked scalar recovery for directly typed fields. Numeric destinations
    /// using deserialize_any (including some untagged enums) are refused, as
    /// are destinations needing document text (JsonValue, serde_json RawValue).
    /// An object with a member named `$serde_json::private::…` constructs only
    /// into a destination requesting a map or struct; inferred shapes
    /// (serde_json::Value, untagged and internally tagged enums) are refused.
    /// A custom visitor remains responsible for conversions it performs itself.
    pub fn construct_native<T: DeserializeOwned>(&self) -> Result<T, Error> {
        if !backend::depth_at_most(self, 128) || self.has_duplicate_names() {
            return Err(de::Error::custom("unsupported native shape"));
        }
        T::deserialize(Item(self.view()))
    }
}

#[cfg(test)]
mod tests {
    use crate::{JsonLimits, JsonValue, NativeBuilder};
    use serde::Deserialize;
    use std::collections::BTreeMap;

    const MARKER: &str = r#"{"$serde_json::private::RawValue":"[1,2]"}"#;

    #[test]
    fn raw_value_marker_object_is_refused_not_reparsed() {
        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct Holder {
            v: JsonValue,
        }
        let nested = JsonValue::parse(format!(r#"{{"v":{MARKER}}}"#)).unwrap();
        assert!(nested.construct_native::<Holder>().is_err());
        let marker = JsonValue::parse(MARKER).unwrap();
        assert!(marker.construct_native::<JsonValue>().is_err());
        assert!(
            marker
                .construct_native::<Box<serde_json::value::RawValue>>()
                .is_err()
        );
        // The member name stays ordinary data for ordinary destinations.
        #[derive(Deserialize, Debug, PartialEq)]
        struct Renamed {
            #[serde(rename = "$serde_json::private::RawValue")]
            raw: String,
        }
        assert_eq!(
            marker.construct_native::<Renamed>().unwrap(),
            Renamed {
                raw: "[1,2]".into()
            }
        );
        let map: BTreeMap<String, String> = marker.construct_native().unwrap();
        assert_eq!(map["$serde_json::private::RawValue"], "[1,2]");
    }

    #[test]
    fn private_names_refuse_inferred_shapes_only() {
        let parse = |s: &str| JsonValue::parse(s).unwrap();
        // serde_json::Value would read these as [1,2], 12 or a parse error.
        for text in [
            MARKER,
            r#"{"$serde_json::private::Number":"12"}"#,
            r#"{"w":"x","$serde_json::private::RawValue":"[1,2]"}"#,
            r#"{"$serde_json::private::RawValue":[1,2]}"#,
            r#"{"v":{"$serde_json::private::RawValue":"[1,2]"}}"#,
            r#"[{"$serde_json::private::Number":"12"}]"#,
        ] {
            assert!(
                parse(text).construct_native::<serde_json::Value>().is_err(),
                "{text}"
            );
        }
        assert!(
            parse(r#"{"$serde_json::private::Number":"12"}"#)
                .construct_native::<serde_json::Number>()
                .is_err()
        );
        // Unrelated objects, near-miss names and string values still infer.
        let v: serde_json::Value = parse(
            r#"{"a":"$serde_json::private::RawValue","$serde_json":["x",null],"b":{"c":true}}"#,
        )
        .construct_native()
        .unwrap();
        assert_eq!(v["a"], "$serde_json::private::RawValue");
        assert_eq!(v["$serde_json"][0], "x");
        assert_eq!(v["b"]["c"], true);
        // Buffering for an untagged enum infers, so it is refused too.
        #[derive(Deserialize)]
        #[serde(untagged)]
        #[allow(dead_code)]
        enum Either {
            Map(BTreeMap<String, String>),
        }
        assert!(parse(MARKER).construct_native::<Either>().is_err());
        assert!(parse(r#"{"a":"b"}"#).construct_native::<Either>().is_ok());
    }

    #[test]
    fn typed_maps_and_structs_keep_private_names_as_keys() {
        #[derive(Deserialize, Debug, PartialEq)]
        struct Literal {
            #[serde(rename = "$serde_json::private::RawValue")]
            raw: String,
            #[serde(rename = "$serde_json::private::Number")]
            number: String,
            w: String,
        }
        #[derive(Deserialize, Debug, PartialEq)]
        struct Outer {
            inner: Literal,
            list: Vec<BTreeMap<String, String>>,
        }
        let text = r#"{"$serde_json::private::RawValue":"[1,2]","$serde_json::private::Number":"12","w":"x"}"#;
        let both = JsonValue::parse(text).unwrap();
        let literal = Literal {
            raw: "[1,2]".into(),
            number: "12".into(),
            w: "x".into(),
        };
        assert_eq!(both.construct_native::<Literal>().unwrap(), literal);
        let map: BTreeMap<String, String> = both.construct_native().unwrap();
        assert_eq!(map.len(), 3);
        assert_eq!(map["$serde_json::private::RawValue"], "[1,2]");
        assert_eq!(map["$serde_json::private::Number"], "12");
        assert_eq!(map["w"], "x");
        // Typed values inside a typed map are still checked individually.
        let values: BTreeMap<String, serde_json::Value> = JsonValue::parse(MARKER)
            .unwrap()
            .construct_native()
            .unwrap();
        assert_eq!(values["$serde_json::private::RawValue"], "[1,2]");
        // Nested directly requested maps and structs keep the keys too.
        let outer = JsonValue::parse(format!(r#"{{"inner":{text},"list":[{MARKER}]}}"#)).unwrap();
        let outer: Outer = outer.construct_native().unwrap();
        assert_eq!(outer.inner, literal);
        assert_eq!(outer.list[0]["$serde_json::private::RawValue"], "[1,2]");
        // A struct may still be read from an array, as before.
        #[derive(Deserialize, Debug, PartialEq)]
        struct Pair {
            a: String,
            b: bool,
        }
        assert_eq!(
            JsonValue::parse(r#"["x",true]"#)
                .unwrap()
                .construct_native::<Pair>()
                .unwrap(),
            Pair {
                a: "x".into(),
                b: true
            }
        );
    }

    #[test]
    fn newtype_structs_request_their_inner_destination() {
        #[derive(Deserialize, Debug, PartialEq)]
        struct Count(u64);
        #[derive(Deserialize, Debug, PartialEq)]
        struct Small(u8);
        #[derive(Deserialize, Debug, PartialEq)]
        struct Ratio(f64);
        #[derive(Deserialize, Debug, PartialEq)]
        struct Name(String);
        #[derive(Deserialize, Debug, PartialEq)]
        struct Record {
            count: Count,
            ratio: Option<Ratio>,
            name: Name,
        }
        let parse = |s: &str| JsonValue::parse(s).unwrap();
        assert_eq!(
            parse("18446744073709551615")
                .construct_native::<Count>()
                .unwrap(),
            Count(u64::MAX)
        );
        for token in ["-1", "1.5", "18446744073709551616"] {
            assert!(parse(token).construct_native::<Count>().is_err(), "{token}");
        }
        assert!(parse("256").construct_native::<Small>().is_err());
        assert_eq!(
            parse("0.1").construct_native::<Ratio>().unwrap(),
            Ratio(0.1)
        );
        assert!(
            parse("9007199254740993")
                .construct_native::<Ratio>()
                .is_err()
        );
        assert_eq!(
            parse(r#"{"count":9007199254740993,"ratio":null,"name":"n"}"#)
                .construct_native::<Record>()
                .unwrap(),
            Record {
                count: Count(9007199254740993),
                ratio: None,
                name: Name("n".into()),
            }
        );
    }

    #[test]
    fn newtype_bytes_borrow_native_octets() {
        struct Octets(Vec<u8>);
        impl<'de> Deserialize<'de> for Octets {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl serde::de::Visitor<'_> for V {
                    type Value = Vec<u8>;
                    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        f.write_str("bytes")
                    }
                    fn visit_bytes<E: serde::de::Error>(self, b: &[u8]) -> Result<Vec<u8>, E> {
                        Ok(b.to_vec())
                    }
                }
                d.deserialize_byte_buf(V).map(Octets)
            }
        }
        #[derive(Deserialize)]
        struct Blob(Octets);
        let mut b = NativeBuilder::new(JsonLimits::default());
        b.bytes(&[0xff, 2]).unwrap();
        let image = b.finish().unwrap();
        assert_eq!(image.construct_native::<Blob>().unwrap().0.0, [0xff, 2]);
        // Authored Base64 text is a string, not octets.
        let text = JsonValue::parse(r#""/wI=""#).unwrap();
        assert!(text.construct_native::<Blob>().is_err());
    }
}
