// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The text of a JSON number.

/// Whether `text` is one number of the JSON grammar.
pub fn is_number(text: &str) -> bool {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let (mantissa, exponent) = split_exponent(text);
    let mantissa = mantissa.strip_prefix('-').unwrap_or(mantissa);
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, "0"));
    let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
    digits(whole)
        && (whole == "0" || !whole.starts_with('0'))
        && digits(fraction)
        && digits(exponent)
}

/// Whether a reader that keeps the number as an `f64` and writes the shortest text for it writes the same value.
pub fn is_exact(text: &str) -> bool {
    // An f64 keeps 15 digits, whatever they are.
    if text.len() <= 15 && !text.contains(['e', 'E']) {
        return true;
    }
    let value = to_f64(text);
    value.is_finite() && decimal(text) == decimal(&shortest(value))
}

/// Writes the number as `JSON.stringify(JSON.parse(text))` of JavaScript.
pub fn write_javascript(out: &mut Vec<u8>, text: &str) {
    // An f64 keeps 15 digits, so only zeros at the end go. JavaScript writes less than 0.000001 with an exponent.
    if text.len() <= 15 && !text.contains(['e', 'E']) && !text.contains("0.000000") {
        let short = match text.contains('.') {
            true => text.trim_end_matches('0').trim_end_matches('.'),
            false => text,
        };
        return out.extend_from_slice(if short == "-0" { "0" } else { short }.as_bytes());
    }
    let value = to_f64(text);
    if value.is_infinite() {
        return out.extend_from_slice(b"null");
    }
    let text = shortest(value.abs());
    let (digits, last) = decimal(&text).unwrap_or_default();
    if digits.is_empty() {
        return out.push(b'0');
    }
    if value < 0.0 {
        out.push(b'-');
    }
    let zeros = |count: i64| "0".repeat(count as usize);
    // The value is 0.DIGITS times ten to the power of `point`.
    let point = last + digits.len() as i64;
    let written = match point {
        1..=21 if last >= 0 => digits + &zeros(last),
        1..=21 => {
            let (whole, fraction) = digits.split_at(point as usize);
            format!("{whole}.{fraction}")
        }
        -5..=0 => format!("0.{}{digits}", zeros(-point)),
        _ => {
            let (first, rest) = digits.split_at(1);
            let dot = if rest.is_empty() { "" } else { "." };
            format!("{first}{dot}{rest}e{:+}", point - 1)
        }
    };
    out.extend_from_slice(written.as_bytes());
}

fn to_f64(text: &str) -> f64 {
    text.parse()
        .expect("each number of the JSON grammar is one of Rust")
}

/// The shortest text that gives `value` back. Of two equally near ones JavaScript takes the even one, and `{:e}` the upper one.
fn shortest(value: f64) -> String {
    let text = format!("{value:e}");
    let (mantissa, _) = split_exponent(&text);
    let digits = mantissa.bytes().filter(u8::is_ascii_digit).count();
    // With a number of digits, Rust rounds to the even one, but next to a power of 2 that text can be another number.
    let even = format!("{value:.*e}", digits - 1);
    if to_f64(&even) == value { even } else { text }
}

fn split_exponent(text: &str) -> (&str, &str) {
    text.split_once(['e', 'E']).unwrap_or((text, "0"))
}

/// The digits of the absolute value without the zeros at both ends, and the power of ten of the last digit.
/// None for an exponent past 32 bits, which no finite `f64` other than 0 has.
fn decimal(text: &str) -> Option<(String, i64)> {
    let (mantissa, exponent) = split_exponent(text.trim_start_matches('-'));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = [whole, fraction].concat();
    let digits = digits.trim_start_matches('0');
    let significant = digits.trim_end_matches('0');
    if significant.is_empty() {
        return Some((String::new(), 0));
    }
    let last = i64::from(exponent.parse::<i32>().ok()?) - fraction.len() as i64
        + (digits.len() - significant.len()) as i64;
    Some((significant.to_string(), last))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_numbers_of_json_are_numbers() {
        for text in [
            "0", "-0", "10", "0.5", "-1.50", "1e5", "1E+05", "0e-0", "12.5e10",
        ] {
            assert!(is_number(text), "{text}");
        }
        for text in [
            "", "-", "01", "-01", "+1", ".5", "1.", "1.e5", "1e", "1e+", "1e5.0", "1e5e5", "--1",
            "0x1", "1_0", "NaN", "Infinity", "-.5", "1.5.5", "1e+-5",
        ] {
            assert!(!is_number(text), "{text}");
        }
    }

    #[test]
    fn a_number_is_exact_if_an_f64_gives_its_value_back() {
        let zeros = "0".repeat(50);
        for text in [
            "1.0",
            "-0",
            "0.1",
            "123456789012345",
            "9007199254740992",
            "1.7976931348623157e308",
            "5e-324",
            "28526167841016.812",
            "100000000000000000000000",
            "12.50e1",
            "0e99999999999999999999999",
            &format!("0.{zeros}15e52"),
            &format!("1{zeros}e-50"),
        ] {
            assert!(is_exact(text), "{text}");
        }
        for text in [
            "9007199254740993",
            "0.1000000000000000055",
            "1e400",
            "-1e400",
            "1e-400",
            "3e-324",
            "1e99999999999999999999999",
            "1e-99999999999999999999999",
            "12345678901234567890",
        ] {
            assert!(!is_exact(text), "{text}");
        }
    }
}
