//! ATLAS acceptance test suite (100+ tests) covering every language boundary.

pub mod helpers;

#[cfg(test)]
mod allocator_tests;
#[cfg(test)]
mod optimizer_tests;
#[cfg(test)]
mod core_tests;
#[cfg(test)]
mod wal_tests;
#[cfg(test)]
mod api_tests;
#[cfg(test)]
mod policy_tests;
#[cfg(test)]
mod sim_tests;
#[cfg(test)]
mod property_tests;
#[cfg(test)]
mod differential_tests;
