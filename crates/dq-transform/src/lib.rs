//! `dq-transform` — embedded jq engine (via `jaq`) and the value adapters
//! that bridge `dq-core::Value` ↔ `jaq_json::Val` ↔ `serde_json::Value`.
//!
//! The public entry point is [`JqEngine`], which compiles a jq expression
//! once and evaluates it against `serde_json::Value` inputs. The
//! `embedded-jq` cargo feature (default-on) gates the heavy implementation;
//! when off, every method returns [`JqError::FeatureDisabled`].
//!
//! With the same feature, `compat` runs programs the way jq itself does, for
//! calls written for jq.
//!
//! # Example
//!
//! ```
//! # #[cfg(feature = "embedded-jq")]
//! # fn main() -> Result<(), dq_transform::JqError> {
//! use dq_transform::JqEngine;
//!
//! let engine = JqEngine::compile(".count |= . + 1")?;
//! let out = engine.run(&serde_json::json!({"count": 1}))?;
//! assert_eq!(out, vec![serde_json::json!({"count": 2})]);
//! # Ok(())
//! # }
//! # #[cfg(not(feature = "embedded-jq"))]
//! # fn main() {}
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(feature = "embedded-jq")]
pub mod compat;
pub mod jq;

pub use jq::{JqEngine, JqError, JqInput, ir_to_val, serde_to_val, val_to_owned_ir, val_to_serde};
