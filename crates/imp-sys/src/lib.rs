//! Raw, unsafe bindings to Ingenic `libimp` (T31, SDK 1.1.6).
//! Use the `imp` crate for the safe API.
#![allow(
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    dead_code,
    unsafe_op_in_unsafe_fn,
    clippy::all
)]
include!(concat!(env!("OUT_DIR"), "/imp.rs"));
