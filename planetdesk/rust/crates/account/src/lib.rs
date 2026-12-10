//! Account plumbing shared by the PC host and the desktop app.
//!
//! The phone and every PC end up on one Firebase uid: Google gives an ID token,
//! Firebase trades it for a session. Both Windows programs use these same steps,
//! so they live here instead of being copied into each binary. The device list
//! itself lives on the relay, not in Firestore, so nothing here knows about it.

pub mod account;
pub mod http;

pub use account::{Credentials, Session};
