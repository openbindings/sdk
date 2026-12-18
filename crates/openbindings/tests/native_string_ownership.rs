use openbindings::*;
use serde::{Serialize, Serializer};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;

const OCTETS: usize = 750_001;

struct Octets(Vec<u8>);
impl Serialize for Octets {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.0)
    }
}
fn native() -> JsonValue {
    JsonValue::from_native(&BTreeMap::from([("const", Octets(vec![0; OCTETS]))])).unwrap()
}
fn base64() -> String {
    // 250_000 complete zero triples, then one zero octet padded to a quartet.
    format!("{}AA==", "A".repeat(OCTETS / 3 * 4))
}
fn registers(document: JsonValue) {
    let mut limits = PreparationLimits::default();
    limits.max_sdk_reservation_bytes = 1_500_000;
    let schema = ExternalSchema {
        uri: "https://native.test/octets".into(),
        document,
    };
    let result = ExternalSchemas::new_with_limits([schema], &limits, &AtomicBool::new(false));
    assert!(result.is_ok(), "a native octet const must fit the budget");
}
fn owned<B: ?Sized + ToOwned>(cow: Cow<'_, B>) -> B::Owned {
    match cow {
        Cow::Owned(owned) => owned,
        Cow::Borrowed(_) => panic!("native output must be owned"),
    }
}
#[test]
fn native_octet_exports_are_owned_canonical_and_outlive_their_owner() {
    let canonical = format!("{{\"const\":\"{}\"}}", base64());
    let owner = native();
    registers(owner.clone());
    let constant = owner.at("/const").unwrap();
    assert_eq!(constant.native_octets(), Some(&vec![0; OCTETS][..]));
    let text = owned(owner.text());
    let source = owned(owner.original_source());
    let first = owned(constant.as_str().unwrap());
    let second = owned(constant.as_str().unwrap());
    registers(owner.clone());
    drop(owner);
    registers(native());
    assert_eq!(text, canonical);
    assert_eq!(source, canonical.as_bytes());
    assert_eq!((first.as_str(), second.as_str()), (&*base64(), &*base64()));
    assert_ne!(
        first.as_ptr(),
        second.as_ptr(),
        "logical strings are independent"
    );
}
#[test]
fn parsed_equivalent_borrows_its_exact_text() {
    let token = format!("{{ \"const\" : \"{}\" }}", base64());
    let source = format!(" {token}\n");
    let parsed = JsonValue::parse(&source).unwrap();
    assert!(matches!(parsed.text(), Cow::Borrowed(text) if text == token));
    assert!(matches!(parsed.original_source(), Cow::Borrowed(bytes) if bytes == source.as_bytes()));
    let constant = parsed.at("/const").unwrap();
    assert_eq!(constant.native_octets(), None);
    assert!(matches!(constant.as_str(), Some(Cow::Borrowed(text)) if text == base64()));
}
