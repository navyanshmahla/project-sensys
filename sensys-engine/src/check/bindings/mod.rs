//! Binding encodings. `approx` treats every binding as an unknown value of its
//! declared type (sound, coarse; used for proofs). `bounded` computes bindings
//! exactly over a bounded symbolic history (used for examples).
pub(crate) mod approx;
pub(crate) mod bounded;
