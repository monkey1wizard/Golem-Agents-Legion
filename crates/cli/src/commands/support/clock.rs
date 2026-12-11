//! Readings of the system clock. The functions live in `pipeline::support::clock`, because
//! the crates below this one read the clock the same way. This module keeps the path that
//! the command handlers already use.

pub(crate) use pipeline::support::clock::*;
