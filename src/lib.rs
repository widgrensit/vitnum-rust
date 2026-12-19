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
//! let mut event = Event::new("claims-42-step-3", "claims-triage", "model.call", SystemTime::now());
//! event.content = Content::Hash(vitnum::commitment(&[0x0b; 32], b"prompt and answer")?);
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
//! Never put personal data in `event_id`, `kind`, `trace_id` or
//! `parent_event_id`: they are hashed into the chain in the clear.

mod client;
mod error;
mod event;
mod jcs;
mod mac;

pub use client::{Builder, Client, Receipt};
pub use error::{ArgError, Error, Reason, Source};
pub use event::{Content, Event, OccurredAt};
pub use jcs::canonical;
pub use mac::{commitment, commitment_of, new_event_id};
