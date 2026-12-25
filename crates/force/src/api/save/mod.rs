//! Saves records of derived structs, and reports on each one.

#[cfg(feature = "bulk")]
mod collections;
#[cfg(feature = "composite")]
mod links;
#[cfg(feature = "composite")]
mod nested;
mod outcome;
#[cfg(feature = "bulk")]
mod smart;

#[cfg(feature = "composite")]
pub(crate) use nested::insert_nested;
pub use outcome::{RowOutcome, SaveFailure, SaveReport};
#[cfg(feature = "bulk")]
pub use smart::Save;
#[cfg(feature = "bulk")]
pub(crate) use smart::{cell, take_id};
