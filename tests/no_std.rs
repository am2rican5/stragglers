//! The macro has to work where `std` is not in scope, and to compile on every platform.
#![no_std]

stragglers::watch!();

#[test]
fn compiles_without_std() {}
