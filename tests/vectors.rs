use serde_json::{Map, Number, Value, json};
use vitnum::{canonical, commitment, commitment_of};

fn vectors() -> Value {
    serde_json::from_str(include_str!("vectors.json")).unwrap()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
#[cfg_attr(
    not(feature = "float_roundtrip"),
    ignore = "serde_json parses some vector numbers one bit off without float_roundtrip"
)]
fn jcs() {
    let v = vectors();
    let key = unhex(v["jcs_commitment_key_hex"].as_str().unwrap());
    for case in v["jcs"].as_array().unwrap() {
        let input: Value = serde_json::from_str(case["input"].as_str().unwrap()).unwrap();
        let want = case["canonical"].as_str().unwrap();
        let got = canonical(&input).unwrap();
        assert_eq!(String::from_utf8(got.clone()).unwrap(), want);
        let hash = case["commitment"].as_str().unwrap();
        assert_eq!(commitment(&key, &got).unwrap(), hash);
        assert_eq!(commitment_of(&key, &input).unwrap(), hash);
    }
}

#[test]
fn hmac_sha256() {
    for case in vectors()["hmac_sha256"].as_array().unwrap() {
        let key = unhex(case["key_hex"].as_str().unwrap());
        let data = case["data"].as_str().unwrap().as_bytes();
        assert_eq!(
            commitment(&key, data).unwrap(),
            case["hex"].as_str().unwrap()
        );
    }
}

#[test]
fn refuses_unsafe_integers() {
    for n in [
        json!(9_007_199_254_740_992_u64),
        json!(-9_007_199_254_740_992_i64),
        json!(u64::MAX),
        json!(i64::MIN),
        json!({"a": [9_007_199_254_740_992_u64]}),
    ] {
        let err = canonical(&n).unwrap_err();
        assert_eq!(err.what(), "unsafe_integer");
    }
    let parsed: Value = serde_json::from_str("[9007199254740993]").unwrap();
    assert!(canonical(&parsed).is_err());
    assert!(commitment_of(&[0; 32], &parsed).is_err());
}

#[test]
fn accepts_large_doubles() {
    assert_eq!(
        canonical(&json!(9_007_199_254_740_992.0_f64)).unwrap(),
        b"9007199254740992"
    );
    assert_eq!(canonical(&json!(1e300)).unwrap(), b"1e+300");
}

// A serde_json::Value cannot hold NaN or an infinity: Number::from_f64
// refuses them, and json! and to_value turn them into null. canonical still
// refuses a non-finite number, which serde_json's arbitrary_precision feature
// could produce.
#[test]
fn non_finite_numbers_cannot_be_built() {
    assert!(Number::from_f64(f64::NAN).is_none());
    assert!(Number::from_f64(f64::INFINITY).is_none());
    assert!(Number::from_f64(f64::NEG_INFINITY).is_none());
}

// A Rust String is always valid UTF-8, so it cannot hold an unpaired
// surrogate, and serde_json refuses one in input text.
#[test]
fn lone_surrogates_cannot_be_built() {
    assert!(serde_json::from_str::<Value>(r#""\ud800""#).is_err());
    assert!(serde_json::from_str::<Value>(r#"{"\udc00":1}"#).is_err());
}

// A serde_json Map keeps one value per key, so two equal keys cannot reach
// canonical. The parser keeps the last one, which is why input that may hold
// duplicates must be checked before it is parsed into a Value.
#[test]
fn duplicate_keys_cannot_be_built() {
    let v: Value = serde_json::from_str(r#"{"a":1,"\u0061":2}"#).unwrap();
    assert_eq!(v.as_object().unwrap().len(), 1);
    let mut m = Map::new();
    m.insert("a".into(), json!(1));
    m.insert("a".into(), json!(2));
    assert_eq!(canonical(&Value::Object(m)).unwrap(), br#"{"a":2}"#);
}

#[test]
fn utf16_key_order() {
    let v = json!({"\u{ff61}": 1, "\u{1f600}": 2});
    assert_eq!(
        String::from_utf8(canonical(&v).unwrap()).unwrap(),
        "{\"\u{1f600}\":2,\"\u{ff61}\":1}"
    );
}

fn arrays(n: usize, inner: Value) -> Value {
    (0..n).fold(inner, |v, _| Value::Array(vec![v]))
}

fn objects(n: usize, inner: Value) -> Value {
    (0..n).fold(inner, |v, _| {
        Value::Object(Map::from_iter([("a".to_owned(), v)]))
    })
}

// Built in code: serde_json's parser stops at 128 levels.
#[test]
fn jcs_depth() {
    let max = vectors()["jcs_depth"]["max_containers"].as_u64().unwrap() as usize;
    assert_eq!(max, 1000);

    let want = format!("{}1{}", "[".repeat(max), "]".repeat(max));
    assert_eq!(canonical(&arrays(max, json!(1))).unwrap(), want.as_bytes());

    let want = format!("{}1{}", r#"{"a":"#.repeat(max), "}".repeat(max));
    assert_eq!(canonical(&objects(max, json!(1))).unwrap(), want.as_bytes());

    let want = format!("{}[]{}", "[".repeat(max - 1), "]".repeat(max - 1));
    assert_eq!(
        canonical(&arrays(max - 1, json!([]))).unwrap(),
        want.as_bytes()
    );

    for refused in [arrays(max + 1, json!(1)), objects(max + 1, json!(1))] {
        assert_eq!(canonical(&refused).unwrap_err().what(), "depth");
    }
}
