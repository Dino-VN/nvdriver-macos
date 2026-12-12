#![no_std]
#![forbid(unsafe_code)]

//! Single-head Turing NVDisplay modesetting and scanout encoders.

extern crate alloc;

pub mod edid;
pub mod instmem;
pub mod modeset;
pub mod pushbuf;
pub mod rm_ctrl;

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests;
