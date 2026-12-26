use hmac::{Hmac, KeyInit, Mac};
use serde_json::Value;
use sha2::Sha256;

use crate::{ArgError, canonical};

const MIN_KEY: usize = 32;

/// The lowercase hex HMAC-SHA256 of `data` under `key`, as `payload_hash`
/// wants it.
///
/// Keep `key` to yourself so that short or guessable content cannot be
/// confirmed by hashing guesses.
///
/// # Errors
///
/// [`ArgError::what`] is `commitment_key` for a key shorter than 32 bytes.
pub fn commitment(key: &[u8], data: &[u8]) -> Result<String, ArgError> {
    if key.len() < MIN_KEY {
        return Err(ArgError::new("commitment_key"));
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes any key length");
    mac.update(data);
    Ok(hex(&mac.finalize().into_bytes()))
}

/// [`commitment`] of the [`canonical`] form of `value`, so that anyone holding
/// the key and their own copy of the content can recompute it in any
/// language.
///
/// # Errors
///
/// A key shorter than 32 bytes, or a value [`canonical`] refuses.
pub fn commitment_of(key: &[u8], value: &Value) -> Result<String, ArgError> {
    commitment(key, &canonical(value)?)
}

/// A new random event id: 40 lowercase hex characters (160 bits) from the
/// operating system's random source.
///
/// # Panics
///
/// If the operating system has no random source.
pub fn new_event_id() -> String {
    let mut bytes = [0; 20];
    getrandom::fill(&mut bytes).expect("the OS random source is available");
    hex(&bytes)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(DIGITS[usize::from(b >> 4)] as char);
        s.push(DIGITS[usize::from(b & 15)] as char);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_key() {
        assert_eq!(
            commitment(&[0; 31], b"x").unwrap_err().what(),
            "commitment_key"
        );
        assert!(commitment(&[0; 32], b"x").is_ok());
    }

    #[test]
    fn event_ids() {
        let a = new_event_id();
        assert_eq!(a.len(), 40);
        assert!(
            a.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_ne!(a, new_event_id());
    }
}
