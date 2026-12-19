use serde_json::{Number, Value};

use crate::ArgError;

const MAX_SAFE: u64 = (1 << 53) - 1;

/// The RFC 8785 (JCS) canonical form of `value`, as UTF-8 bytes.
///
/// Object keys are sorted by UTF-16 code units, numbers are written as
/// ECMAScript writes them, strings are escaped as `JSON.stringify` does. The
/// same value gives the same bytes in every Vitnum client.
///
/// # Errors
///
/// An integer above 2^53 - 1 in magnitude, which a double cannot hold
/// exactly, and a number that is not finite.
///
/// `serde_json::to_value` turns a non-finite `f64` into `null`, so check
/// floats before converting your own types. A `Value` keeps one entry per
/// key; the parser keeps the last of two equal keys without saying so.
///
/// This crate turns on serde_json's `float_roundtrip` feature so that parsed
/// JSON text gives the nearest double, as other languages' parsers do;
/// without it some decimals parse one bit off and hash differently.
pub fn canonical(value: &Value) -> Result<Vec<u8>, ArgError> {
    let mut out = Vec::new();
    write(value, &mut out)?;
    Ok(out)
}

fn write(value: &Value, out: &mut Vec<u8>) -> Result<(), ArgError> {
    match value {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        Value::Number(n) => out.extend_from_slice(number(n)?.as_bytes()),
        Value::String(s) => string(s, out),
        Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write(item, out)?;
            }
            out.push(b']');
        }
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
            out.push(b'{');
            for (i, (k, v)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                string(k, out);
                out.push(b':');
                write(v, out)?;
            }
            out.push(b'}');
        }
    }
    Ok(())
}

fn number(n: &Number) -> Result<String, ArgError> {
    if let Some(u) = n.as_u64() {
        return safe(u).map(|()| u.to_string());
    }
    if let Some(i) = n.as_i64() {
        return safe(i.unsigned_abs()).map(|()| i.to_string());
    }
    match n.as_f64() {
        Some(f) if f.is_finite() => Ok(double(f)),
        _ => Err(ArgError::new("number is not finite")),
    }
}

fn safe(magnitude: u64) -> Result<(), ArgError> {
    if magnitude <= MAX_SAFE {
        Ok(())
    } else {
        Err(ArgError::new("integer above 2^53 - 1"))
    }
}

// ECMAScript Number::toString, from the shortest round-trip digits that
// `{:e}` gives: value = 0.DIGITS * 10^n.
fn double(f: f64) -> String {
    if f == 0.0 {
        return "0".to_owned();
    }
    let sci = format!("{:e}", f.abs());
    let (mantissa, exp) = sci.split_once('e').expect("{:e} has an exponent");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    let n = exp.parse::<i32>().expect("{:e} exponent is an integer") + 1;
    let mut out = String::new();
    if f < 0.0 {
        out.push('-');
    }
    if k <= n && n <= 21 {
        out.push_str(&digits);
        out.extend(std::iter::repeat_n('0', (n - k) as usize));
    } else if 0 < n && n <= 21 {
        let (int, frac) = digits.split_at(n as usize);
        out.push_str(int);
        out.push('.');
        out.push_str(frac);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-n) as usize));
        out.push_str(&digits);
    } else {
        let (first, rest) = digits.split_at(1);
        out.push_str(first);
        if !rest.is_empty() {
            out.push('.');
            out.push_str(rest);
        }
        let e = n - 1;
        out.push('e');
        out.push(if e < 0 { '-' } else { '+' });
        out.push_str(&e.abs().to_string());
    }
    out
}

fn string(s: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    for c in s.chars() {
        match c {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\u{8}' => out.extend_from_slice(b"\\b"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\u{c}' => out.extend_from_slice(b"\\f"),
            '\r' => out.extend_from_slice(b"\\r"),
            c if c < ' ' => out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes()),
            c => {
                let mut buf = [0; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles() {
        for (f, s) in [
            (1.0, "1"),
            (-1.5, "-1.5"),
            (-0.0, "0"),
            (123.456, "123.456"),
            (1e21, "1e+21"),
            (1.5e-7, "1.5e-7"),
            (-2.5e-7, "-2.5e-7"),
            (1e-6, "0.000001"),
            (0.5, "0.5"),
            (1.25e25, "1.25e+25"),
            (f64::MAX, "1.7976931348623157e+308"),
            (f64::MIN_POSITIVE, "2.2250738585072014e-308"),
        ] {
            assert_eq!(double(f), s, "{f}");
        }
    }

    #[test]
    fn integers() {
        assert_eq!(number(&Number::from(MAX_SAFE)).unwrap(), "9007199254740991");
        assert_eq!(
            number(&Number::from(-(MAX_SAFE as i64))).unwrap(),
            "-9007199254740991"
        );
        assert!(number(&Number::from(MAX_SAFE + 1)).is_err());
        assert!(number(&Number::from(-(MAX_SAFE as i64) - 1)).is_err());
        assert!(number(&Number::from(u64::MAX)).is_err());
        assert!(number(&Number::from(i64::MIN)).is_err());
    }

    #[test]
    fn control_characters() {
        let mut out = Vec::new();
        string("\u{0}\u{8}\u{c}\u{1f}\u{7f}\u{2028}", &mut out);
        assert_eq!(out, "\"\\u0000\\b\\f\\u001f\u{7f}\u{2028}\"".as_bytes());
    }
}
