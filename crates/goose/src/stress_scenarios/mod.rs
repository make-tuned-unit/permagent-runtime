//! In-crate deterministic agent stress scenarios (see `crates/permagent-stress`).
//! librarian.rs and playbook.rs are child modules of the code they exercise
//! (declared next to it with `#[path]`) so they can reach private items.
pub mod council;
