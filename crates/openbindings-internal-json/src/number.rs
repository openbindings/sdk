//! A borrowed exact JSON number: its value, compared and read without rounding.
use crate::{JsonRef, decimal::Decimal};
use std::{borrow::Cow, cmp::Ordering, fmt};

/// An exact borrowed JSON number. Equality and ordering compare mathematical
/// values, so `1`, `1.0` and `10e-1` are equal and `1e400` orders above every
/// `i64`. Nothing passes through a binary float. [`JsonRef::as_number`] returns
/// one for a number token.
///
/// ```
/// # use openbindings_internal_json as openbindings;
/// use openbindings::JsonValue;
/// let values = JsonValue::parse("[10e-1, 2, 1e400, -0.50]").unwrap();
/// let numbers: Vec<_> = values.view().elements().unwrap().map(|v| v.as_number().unwrap()).collect();
/// assert_eq!(numbers[0].to_i64(), Some(1));
/// assert!(numbers[2] > numbers[1]);
/// assert_eq!(numbers[2].to_i64(), None);
/// assert_eq!(numbers[3].canonical_text(16).as_deref(), Some("-0.5"));
/// assert_eq!(numbers[2].canonical_text(16), None);
/// ```
#[derive(Clone, Copy)]
pub struct JsonNumberRef<'a> {
    pub(crate) json: JsonRef<'a>,
}
impl fmt::Debug for JsonNumberRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("JsonNumberRef").field(&self.json).finish()
    }
}
impl<'a> JsonNumberRef<'a> {
    /// Borrow the exact authored token and its original source location.
    pub fn json(self) -> JsonRef<'a> {
        self.json
    }
    /// Whether the value is an integer, however it is spelled: `2.0` and `1e3` are.
    pub fn is_integer(self) -> bool {
        self.value().is_integer()
    }
    /// The value as an `i64`, or `None` when it is not an integer or is outside that range.
    pub fn to_i64(self) -> Option<i64> {
        // An integer's canonical numeral is its plain digits, which fit 20 bytes for
        // every i64; anything longer or with a fraction is out of range.
        if let Some((neg, n)) = self.json.integer_parts() {
            return i64::try_from(if neg {
                n.wrapping_neg() as i128
            } else {
                i128::try_from(n).ok()?
            })
            .ok();
        }
        self.canonical_text(20)?.parse().ok()
    }
    /// The value as a `u64`, or `None` when it is not an integer or is outside that range.
    pub fn to_u64(self) -> Option<u64> {
        if let Some((neg, n)) = self.json.integer_parts() {
            return (!neg).then(|| u64::try_from(n).ok()).flatten();
        }
        self.canonical_text(20)?.parse().ok()
    }
    /// The value's plain decimal numeral: an optional `-`, digits, and a fraction only
    /// when the value is not an integer, with no exponent and no trailing fraction
    /// zeros. Zero, `-0` included, is `0`. Each value has exactly one such numeral,
    /// and it is derived from the exact token. Borrowed when the token is already in
    /// this form.
    ///
    /// Returns `None` when the numeral would exceed `max_len` bytes or its storage
    /// cannot be reserved. Short tokens such as `1e1000000000` can represent very
    /// long numerals, so the length is computed before any text is built.
    pub fn canonical_text(self, max_len: usize) -> Option<Cow<'a, str>> {
        canonical(self.token(), max_len)
    }
    fn value(self) -> Decimal {
        Decimal::parse(self.token())
    }
    // The exact token, borrowed for as long as the number is.
    fn token(self) -> &'a str {
        self.json.number_text().expect("a number")
    }
}
impl PartialEq for JsonNumberRef<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.value() == other.value()
    }
}
impl Eq for JsonNumberRef<'_> {}
impl PartialOrd for JsonNumberRef<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for JsonNumberRef<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.value().compare(&other.value())
    }
}

/// The plain numeral of a JSON number token, or `None` when it would exceed `max_len`.
fn canonical(token: &str, max_len: usize) -> Option<Cow<'_, str>> {
    let (negative, unsigned) = match token.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, token),
    };
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(at) => (&unsigned[..at], Some(&unsigned[at + 1..])),
        None => (unsigned, None),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = || whole.bytes().chain(fraction.bytes());
    let total = whole.len() + fraction.len();
    let leading = digits().take_while(|b| *b == b'0').count();
    if leading == total {
        return (max_len > 0).then_some(Cow::Borrowed("0"));
    }
    // Already plain: no exponent, no trailing fraction zero, no leading `-0`.
    if exponent.is_none() && !fraction.ends_with('0') {
        return (token.len() <= max_len).then_some(Cow::Borrowed(token));
    }
    let trailing = digits().rev().take_while(|b| *b == b'0').count();
    let significant = total - leading - trailing;
    // The value is the significant digits scaled by 10^scale. An exponent too long
    // for i128 makes a numeral no length limit admits.
    let exponent: i128 = match exponent {
        None => 0,
        Some(text) => text.strip_prefix('+').unwrap_or(text).parse().ok()?,
    };
    let scale = exponent
        .checked_sub(fraction.len() as i128)?
        .checked_add(trailing as i128)?;
    // A plain numeral has at least |scale| digits. Bound the scale before
    // negating it or adding digits, even at the extremes of i128.
    if scale.unsigned_abs() > max_len as u128 {
        return None;
    }
    let significant_len = significant as i128;
    let length = i128::from(negative)
        + if scale >= 0 {
            significant_len + scale
        } else if significant_len > -scale {
            significant_len + 1
        } else {
            2 - scale
        };
    if length > max_len as i128 {
        return None;
    }
    let mut text = String::new();
    text.try_reserve_exact(length as usize).ok()?;
    if negative {
        text.push('-');
    }
    let mut kept = digits().skip(leading).take(significant).map(char::from);
    if scale >= 0 {
        text.extend(kept);
        text.extend(std::iter::repeat_n('0', scale as usize));
    } else if significant_len > -scale {
        text.extend(kept.by_ref().take((significant_len + scale) as usize));
        text.push('.');
        text.extend(kept);
    } else {
        text.push_str("0.");
        text.extend(std::iter::repeat_n(
            '0',
            (-scale - significant_len) as usize,
        ));
        text.extend(kept);
    }
    debug_assert_eq!(text.len() as i128, length);
    Some(Cow::Owned(text))
}

#[cfg(test)]
mod tests {
    use super::canonical;

    #[test]
    fn canonical_numerals_are_plain_exact_and_bounded() {
        for (token, expected) in [
            ("0", Some("0")),
            ("-0", Some("0")),
            ("-0.000e5", Some("0")),
            ("12", Some("12")),
            ("-12.5", Some("-12.5")),
            ("1.50", Some("1.5")),
            ("1.0", Some("1")),
            ("1e2", Some("100")),
            ("1E+2", Some("100")),
            ("12.34e1", Some("123.4")),
            ("1e-2", Some("0.01")),
            ("-25e-3", Some("-0.025")),
            ("0.00100", Some("0.001")),
            ("100e-2", Some("1")),
            ("9223372036854775808", Some("9223372036854775808")),
            ("1e400", None),
            ("1e99999999999999999999999999999999999999999", None),
            ("1e-99999999999999999999999999999999999999999", None),
        ] {
            assert_eq!(canonical(token, 32).as_deref(), expected, "{token}");
        }
        assert_eq!(canonical("-12.5", 5).as_deref(), Some("-12.5"));
        assert_eq!(canonical("-12.5", 4), None);
        assert_eq!(canonical("125e-1", 3), None);
        assert_eq!(canonical("0", 0), None);
    }

    #[test]
    fn unrepresentable_capacity_is_declined_even_with_an_unlimited_budget() {
        let token = format!("1e{}", isize::MAX);
        assert_eq!(canonical(&token, usize::MAX), None);
    }

    #[test]
    fn extreme_scales_exceed_the_numeral_budget() {
        for exponent in [i128::MAX, i128::MAX - 1, i128::MIN, i128::MIN + 1] {
            let value = crate::JsonValue::parse(format!("-12e{exponent}")).unwrap();
            let number = value.view().as_number().unwrap();
            assert_eq!(number.canonical_text(256), None);
            assert_eq!(number.to_i64(), None);
            assert_eq!(number.to_u64(), None);
        }
    }

    #[test]
    fn numbers_compare_and_convert_by_exact_value() {
        let values = crate::JsonValue::parse(
            "[-0, 0, 1.0, 1, 9007199254740993, 9007199254740992, 18446744073709551615, \
             18446744073709551616, -9223372036854775808, 1.5, 1e2, -1e400]",
        )
        .unwrap();
        let n: Vec<_> = (values.view().elements().unwrap())
            .map(|v| v.as_number().unwrap())
            .collect();
        assert_eq!(n[0], n[1]);
        assert_eq!(n[2], n[3]);
        assert!(n[4] > n[5]);
        assert!(n[11] < n[0]);
        assert_eq!(n[6].to_u64(), Some(u64::MAX));
        assert_eq!((n[6].to_i64(), n[7].to_u64()), (None, None));
        assert_eq!(n[8].to_i64(), Some(i64::MIN));
        assert_eq!(n[8].to_u64(), None);
        assert_eq!((n[9].to_i64(), n[9].is_integer()), (None, false));
        assert_eq!((n[10].to_i64(), n[10].is_integer()), (Some(100), true));
        assert_eq!((n[11].to_i64(), n[11].is_integer()), (None, true));
    }
}
