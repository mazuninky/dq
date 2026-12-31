//! `dq jq` is jq: the same bytes and the same exit code.
//!
//! - `jq/upstream.rs`: jq's own tests.
//! - `jq/calls.rs`: a table of calls recorded from jq 1.8.2.
//! - `jq/differences.txt`: where these two differ from jq, and how
//!   (`jq/known.rs`).
//! - `jq/beyond.rs`: what jq does not have: the other formats, the call
//!   through a link named `jq`, and nothing of dq showing.
//!
//! `jq/record.py` makes the recordings; the tests need no jq.

#[path = "jq/beyond.rs"]
mod beyond;
#[path = "jq/calls.rs"]
mod calls;
#[path = "jq/known.rs"]
mod known;
#[path = "jq/run.rs"]
mod run;
#[path = "jq/upstream.rs"]
mod upstream;
