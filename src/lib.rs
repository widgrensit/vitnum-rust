//! Send AI events to a [Vitnum](https://vitnum.eu) server and get receipts back.
//!
//! ```no_run
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! use std::time::SystemTime;
//! use vitnum::{Client, Content, Event};
//!
//! let client = Client::builder("https://vitnum.example.eu")
//!     .key_env("VITNUM_KEY")
//!     .build()?;
//!
//! // A secret of at least 32 bytes that you keep, here as 64 hex digits.
//! let secret = std::env::var("VITNUM_COMMITMENT_KEY")?;
//! let commitment_key: Vec<u8> = (0..secret.len())
//!     .step_by(2)
//!     .map(|i| u8::from_str_radix(&secret[i..i + 2], 16))
//!     .collect::<Result<_, _>>()?;
//!
//! let mut event = Event::new(vitnum::new_event_id(), "claims-triage", "model.call", SystemTime::now());
//! event.content = Content::Hash(vitnum::commitment(&commitment_key, b"prompt and answer")?);
//!
//! let receipt = client.send(&event).await?;
//! println!("{} {}", receipt.sequence_num, receipt.event_hash);
//! # Ok(())
//! # }
//! ```
//!
//! A 503 or 429 that asks for a short wait, a 502, 504, timeout or lost
//! connection is retried with the same body, so the same `event_id` is sent
//! each time and the server never records the event twice. Retries stop at the
//! deadline. Anything else is returned as it is; redirects are not followed.
//!
//! To let the server tell a lost event from one that never happened, send
//! through a [`NumberedSource`]: it numbers each event, sends heartbeats
//! while it is quiet, and `vitnum.source_closed` when closed.
//!
//! Never put personal data in `event_id`, `kind`, `trace_id` or
//! `parent_event_id`: they are hashed into the chain in the clear.
//!
//! The default `float_roundtrip` feature makes serde_json parse JSON text to
//! the nearest double, as other languages do. Turned off, some decimals parse
//! one bit off, and [`commitment_of`] over parsed JSON then differs from the
//! other Vitnum clients.

mod client;
mod error;
mod event;
mod jcs;
mod mac;
mod source;

pub use client::{Builder, Client, Receipt};
pub use error::{ArgError, Error, Reason, Source};
pub use event::{Content, Event, OccurredAt};
pub use jcs::canonical;
pub use mac::{commitment, commitment_of, new_event_id};
pub use source::NumberedSource;
