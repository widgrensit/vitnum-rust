use serde_json::{Number, Value};

use crate::ArgError;

const MAX_SAFE: u64 = (1 << 53) - 1;
const MAX_DEPTH: usize = 1000;

/// The RFC 8785 (JCS) canonical form of `value`, as UTF-8 bytes.
///
/// Object keys are sorted by UTF-16 code units, numbers are written as
/// ECMAScript writes them, strings are escaped as `JSON.stringify` does. The
/// same value gives the same bytes in every Vitnum client.
///
/// # Errors
///
/// [`ArgError::what`] is `unsafe_integer` for an integer above 2^53 - 1 in
/// magnitude, which a double cannot hold exactly, `non_finite_number` for a
/// number that is not finite, and `depth` for arrays and objects nested more
/// than 1,000 deep. A `Value` owns its children, so it cannot be cyclic.
///
/// `serde_json::to_value` turns a non-finite `f64` into `null`, so check
/// floats before converting your own types. A `Value` keeps one entry per
/// key; the parser keeps the last of two equal keys without saying so.
///
/// The default `float_roundtrip` feature turns on serde_json's feature of the
/// same name, so that parsed JSON text gives the nearest double, as other
/// languages' parsers do. Without it serde_json parses some decimals one bit
/// off, and their hashes then differ from the other Vitnum clients.
pub fn canonical(value: &Value) -> Result<Vec<u8>, ArgError> {
    let mut out = Vec::new();
    write(value, &mut out, 0)?;
    Ok(out)
}

fn write(value: &Value, out: &mut Vec<u8>, depth: usize) -> Result<(), ArgError> {
    match value {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        Value::Number(n) => out.extend_from_slice(number(n)?.as_bytes()),
        Value::String(s) => string(s, out),
        Value::Array(_) | Value::Object(_) if depth == MAX_DEPTH => {
            return Err(ArgError::new("depth"));
        }
        Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write(item, out, depth + 1)?;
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
                write(v, out, depth + 1)?;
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
    n.as_f64()
        .and_then(double)
        .ok_or(ArgError::new("non_finite_number"))
}

fn safe(magnitude: u64) -> Result<(), ArgError> {
    if magnitude <= MAX_SAFE {
        Ok(())
    } else {
        Err(ArgError::new("unsafe_integer"))
    }
}

// ECMAScript Number::toString. The digits come from serde_json's serializer
// (ryu or zmij), which gives the shortest round-trip digits and breaks exact
// ties to even as ECMAScript does; Rust's `{:e}`, and Number's Display in
// serde_json before 1.0.85, break them upwards. Only the layout is ours:
// value = 0.DIGITS * 10^n.
fn double(f: f64) -> Option<String> {
    if f == 0.0 {
        return Some("0".to_owned());
    }
    let text = serde_json::to_string(&f.abs()).ok()?;
    let (mantissa, exp) = match text.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.parse::<i32>().ok()?),
        None => (text.as_str(), 0),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all = format!("{int}{frac}");
    let digits = all.trim_start_matches('0');
    let n = int.len() as i32 + exp - (all.len() - digits.len()) as i32;
    let digits = digits.trim_end_matches('0');
    let k = digits.len() as i32;

    let mut out = String::new();
    if f < 0.0 {
        out.push('-');
    }
    if k <= n && n <= 21 {
        out.push_str(digits);
        out.extend(std::iter::repeat_n('0', (n - k) as usize));
    } else if 0 < n && n <= 21 {
        let (int, frac) = digits.split_at(n as usize);
        out.push_str(int);
        out.push('.');
        out.push_str(frac);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-n) as usize));
        out.push_str(digits);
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
    Some(out)
}

// What JSON.stringify writes for each control character.
const CONTROL: [&[u8]; 32] = [
    br"\u0000", br"\u0001", br"\u0002", br"\u0003", br"\u0004", br"\u0005", br"\u0006", br"\u0007",
    br"\b", br"\t", br"\n", br"\u000b", br"\f", br"\r", br"\u000e", br"\u000f", br"\u0010",
    br"\u0011", br"\u0012", br"\u0013", br"\u0014", br"\u0015", br"\u0016", br"\u0017", br"\u0018",
    br"\u0019", br"\u001a", br"\u001b", br"\u001c", br"\u001d", br"\u001e", br"\u001f",
];

fn string(s: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let escape: &[u8] = match b {
            b'"' => br#"\""#,
            b'\\' => br"\\",
            0..0x20 => CONTROL[usize::from(b)],
            _ => continue,
        };
        out.extend_from_slice(&bytes[start..i]);
        out.extend_from_slice(escape);
        start = i + 1;
    }
    out.extend_from_slice(&bytes[start..]);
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
            (5e-324, "5e-324"),
            (1e20, "100000000000000000000"),
            (1.2345678901234568e20, "123456789012345680000"),
            (4503599627370497.5, "4503599627370498"),
            (123456789.125, "123456789.125"),
            (0.30000000000000004, "0.30000000000000004"),
        ] {
            assert_eq!(double(f).unwrap(), s, "{f}");
        }
    }

    // Exact ties between two shortest digit strings go to the even one, as
    // ECMAScript does. Written as text: clippy would round the literals.
    #[test]
    fn ties_to_even() {
        for (text, s) in [
            ("1125899906842624.25", "1125899906842624.2"),
            ("1125899906842624.75", "1125899906842624.8"),
            ("1935991305659584.25", "1935991305659584.2"),
            ("19626323498223.3125", "19626323498223.312"),
            ("-1125899906842624.25", "-1125899906842624.2"),
        ] {
            assert_eq!(double(text.parse().unwrap()).unwrap(), s, "{text}");
        }
    }

    #[test]
    fn integers() {
        assert_eq!(number(&Number::from(MAX_SAFE)).unwrap(), "9007199254740991");
        assert_eq!(
            number(&Number::from(-(MAX_SAFE as i64))).unwrap(),
            "-9007199254740991"
        );
        for n in [
            Number::from(MAX_SAFE + 1),
            Number::from(-(MAX_SAFE as i64) - 1),
            Number::from(u64::MAX),
            Number::from(i64::MIN),
        ] {
            assert_eq!(number(&n).unwrap_err().what(), "unsafe_integer");
        }
    }

    #[test]
    fn control_characters() {
        let mut out = Vec::new();
        string("a\u{0}\u{8}\u{c}\u{1f}\u{7f}\u{2028}\"\\\u{e5}z", &mut out);
        assert_eq!(
            out,
            "\"a\\u0000\\b\\f\\u001f\u{7f}\u{2028}\\\"\\\\\u{e5}z\"".as_bytes()
        );
        for c in 0u8..0x20 {
            let mut out = Vec::new();
            string(&char::from(c).to_string(), &mut out);
            let want = match c {
                0x08 => r#""\b""#.to_owned(),
                0x09 => r#""\t""#.to_owned(),
                0x0a => r#""\n""#.to_owned(),
                0x0c => r#""\f""#.to_owned(),
                0x0d => r#""\r""#.to_owned(),
                _ => format!("\"\\u{c:04x}\""),
            };
            assert_eq!(String::from_utf8(out).unwrap(), want, "{c}");
        }
    }

    #[test]
    fn depth() {
        let nest = |n: usize| (0..n).fold(Value::Null, |v, _| Value::Array(vec![v]));
        assert!(canonical(&nest(MAX_DEPTH)).is_ok());
        assert_eq!(canonical(&nest(MAX_DEPTH + 1)).unwrap_err().what(), "depth");
        let obj = (0..MAX_DEPTH + 1).fold(Value::Null, |v, _| {
            Value::Object(serde_json::Map::from_iter([("k".to_owned(), v)]))
        });
        assert_eq!(canonical(&obj).unwrap_err().what(), "depth");
    }
}
