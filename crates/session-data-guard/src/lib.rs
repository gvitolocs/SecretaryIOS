//! LA-C108: the check that the owner's session data never lands on GitHub.
//!
//! An agent committed helper scripts holding the owner's account details, Keep
//! secret names (`secret://personal/prod#KEEP_…`) and approval ids to a branch of
//! this public repository. GitHub cannot refuse a push, so this crate is the check
//! that fails loudly instead: four rules over the lines a change adds
//! ([`rules::scan`]), a git front end for them ([`git`]) and a watch loop that
//! reports what a timer finds on the remote ([`watch`]).
//!
//! A hit is reported as `rule path:line`. The matched text is never carried in a
//! [`rules::Hit`] and never printed.

pub mod git;
pub mod report;
pub mod rules;
pub mod watch;

pub use rules::{scan, scan_with, Ctx, Hit, Rule};
