//! IOKit platform adapters and the TU106 GSP-RM boot lifecycle.

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod allocator;
#[cfg(not(test))]
mod ffi;
#[cfg(not(test))]
mod panic;

mod display;
mod fw;
mod gpu_rm;
mod gpu_vm;
mod gsp_boot;
mod gsp_queue;
mod hal_dma;
mod hal_mmio;
mod hal_pci;
mod hal_time;
mod rm_dispatch;
mod tu106;

#[cfg(test)]
mod tests;
