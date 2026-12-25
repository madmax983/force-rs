//! Decimal numbers as text, without the rounding of `f64`.

/// More than any Salesforce number needs, so `1E999999` cannot fill memory.
const MAX_EXPONENT: u32 = 100;

/// Plain decimal digits, without an exponent, leading zeros or trailing zeros.
pub fn canonical_number(text: &str) -> Option<String> {
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (mantissa, exponent) = match unsigned.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
        None => (unsigned, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut digits = format!("{whole}{fraction}");
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if digits.bytes().all(|b| b == b'0') {
        return Some("0".to_string());
    }
    if exponent.unsigned_abs() > MAX_EXPONENT {
        return None;
    }

    let mut point = i32::try_from(whole.len()).ok()? + exponent;
    while point <= 0 {
        digits.insert(0, '0');
        point += 1;
    }
    let point = usize::try_from(point).ok()?;
    while digits.len() < point {
        digits.push('0');
    }
    let (whole, fraction) = digits.split_at(point);
    let whole = whole.trim_start_matches('0');
    let fraction = fraction.trim_end_matches('0');
    let sign = if negative { "-" } else { "" };
    let whole = if whole.is_empty() { "0" } else { whole };
    Some(if fraction.is_empty() {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{fraction}")
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn numbers_share_one_form() {
        for (text, form) in [
            ("1.50", "1.5"),
            ("1.39E8", "139000000"),
            ("+007", "7"),
            ("-0.0", "0"),
            (".5", "0.5"),
            ("12.5e-3", "0.0125"),
            ("-100", "-100"),
        ] {
            assert_eq!(canonical_number(text).as_deref(), Some(form), "{text}");
        }
        for bad in ["", ".", "-", "1e", "E5", "1,000", "NaN", "inf", "1E101"] {
            assert_eq!(canonical_number(bad), None, "{bad}");
        }
    }

    proptest! {
        #[test]
        fn a_canonical_number_is_the_same_number(value in -1e15..1e15_f64) {
            let canonical = canonical_number(&format!("{value:e}"));
            prop_assert_eq!(canonical.as_ref().and_then(|n| n.parse::<f64>().ok()), Some(value));
            // Reading the result again changes nothing.
            prop_assert_eq!(canonical.as_deref().and_then(canonical_number), canonical);
        }
    }
}
