//! Security layer: validation of untrusted input, path safety, and bounded
//! archive handling. See `docs/security.md` for the full threat model.

pub mod archive;
pub mod path_safety;
pub mod staging;
pub mod validation;
