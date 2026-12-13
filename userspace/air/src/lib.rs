// SPDX-License-Identifier: MIT
//
// nvd-air: Apple AIR parser and offline SM75 compiler through Mesa NIR and NAK.
//
// All bitstream/IR parsing modules forbid `unsafe` code; `unsafe` is strictly
// isolated to the thin C FFI layers in `ffi.rs` and `nir_ffi.rs`.

#![deny(unsafe_code)]

pub mod bitstream;
#[cfg(any(test, feature = "mesa"))]
mod builtins;
pub mod cache;
pub mod cfg;
pub mod ir;
#[cfg(any(test, feature = "mesa"))]
mod lower_air;
#[cfg(any(test, feature = "mesa"))]
mod lower_compute;
#[cfg(any(test, feature = "mesa"))]
mod lower_graphics;
#[cfg(any(test, feature = "mesa"))]
mod lower_texture;
pub mod metadata;
pub mod metallib;
pub mod parser;
#[cfg(any(test, feature = "mesa"))]
pub mod pipeline;
pub mod preflight;
pub mod provenance;
pub mod specialize;

#[allow(unsafe_code)]
pub mod ffi;

#[cfg(any(test, feature = "mesa"))]
#[allow(unsafe_code)]
pub mod nir_ffi;

pub use ir::{
    AirAccess, AirArg, AirArgKind, AirBlock, AirConstant, AirInstr, AirInstrKind, AirKernel,
    AirMeshMetadata, AirMeshTopology, AirModule, AirStage, AirType,
};
pub use parser::parse_air_module;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitstream::{decode_signed_vbr, unwrap_bitcode, BitCursor, DARWIN_WRAPPER_MAGIC};

    #[test]
    fn test_unwrap_darwin_wrapper() {
        let mut buf = vec![0u8; 28];
        buf[0..4].copy_from_slice(&DARWIN_WRAPPER_MAGIC.to_le_bytes());
        buf[8..12].copy_from_slice(&20u32.to_le_bytes()); // offset
        buf[12..16].copy_from_slice(&8u32.to_le_bytes()); // size
        buf[20..24].copy_from_slice(b"BC\xC0\xDE");
        buf[24..28].copy_from_slice(&[1, 2, 3, 4]);

        let unwrapped = unwrap_bitcode(&buf).expect("valid wrapper");
        assert_eq!(unwrapped.len(), 8);
        assert_eq!(&unwrapped[..4], b"BC\xC0\xDE");
    }

    #[test]
    fn test_unwrap_rejects_bad_magic() {
        assert!(unwrap_bitcode(b"NOPE1234").is_err());
        assert!(unwrap_bitcode(&[0xDE, 0xC0, 0x17, 0x0B]).is_err());
    }

    #[test]
    fn test_bitcursor_vbr_and_signed() {
        // 6-bit VBR: value 5 (0b000101), followed by value 64 = (0b1_00000, 0b0_00010)
        // bits: 000101 | 100000 | 000010 (LSB first)
        let bits: u32 = 5 | (0b10_0000 << 6) | (0b00_0010 << 12);
        let bytes = bits.to_le_bytes();
        let mut c = BitCursor::new(&bytes);
        assert_eq!(c.read_vbr(6).unwrap(), 5);
        assert_eq!(c.read_vbr(6).unwrap(), 64);

        assert_eq!(decode_signed_vbr(0), 0);
        assert_eq!(decode_signed_vbr(2), 1);
        assert_eq!(decode_signed_vbr(3), -1);
        assert_eq!(decode_signed_vbr(8), 4);
        assert_eq!(decode_signed_vbr(62), 31);
        assert_eq!(decode_signed_vbr(1), i64::MIN);
    }

    #[test]
    fn test_parse_captured_air_if_present() {
        let home = std::env::var("HOME").unwrap_or_default();
        let path = format!("{}/nvd-build/air-tests/vec_add.air", home);
        let Ok(bytes) = std::fs::read(&path) else {
            return; // Offline fixture not generated yet; tested in test-air-pipeline.sh
        };
        let module = parse_air_module(&bytes).expect("parse vec_add.air");
        assert!(module.target_triple.starts_with("air64"));
        assert_eq!(module.kernels.len(), 1);
        let k = &module.kernels[0];
        assert_eq!(k.name, "vec_add");
        assert_eq!(k.args.len(), 4);
        assert_eq!(k.args[0].kind, AirArgKind::Buffer);
        assert_eq!(k.args[0].buffer_index, 0);
        assert_eq!(k.args[0].address_space, 1);
        assert_eq!(k.args[1].buffer_index, 1);
        assert_eq!(k.args[2].buffer_index, 2);
        assert_eq!(k.args[3].kind, AirArgKind::ThreadPositionInGrid);
        assert_eq!(k.blocks.len(), 1);
        assert!(!k.blocks[0].instrs.is_empty());

        let dump = module.dump_ir();
        assert!(dump.contains("define kernel void @vec_add"));
        assert!(dump.contains("fadd float"));
        assert!(dump.contains("ret void"));
    }

    #[test]
    fn test_parse_saxpy_int_cond_barrier_if_present() {
        let home = std::env::var("HOME").unwrap_or_default();

        if let Ok(bytes) = std::fs::read(format!("{}/nvd-build/air-tests/saxpy.air", home)) {
            let m = parse_air_module(&bytes).expect("parse saxpy.air");
            assert_eq!(m.kernels.len(), 1);
            let k = &m.kernels[0];
            assert_eq!(k.name, "saxpy");
            assert_eq!(k.args.len(), 5);
            assert_eq!(k.args[3].buffer_index, 3);
            assert_eq!(k.args[3].address_space, 2); // constant address space
            let dump = m.dump_ir();
            assert!(dump.contains("fmul float"));
            assert!(dump.contains("fadd float"));
        }

        if let Ok(bytes) = std::fs::read(format!("{}/nvd-build/air-tests/int_cond.air", home)) {
            let m = parse_air_module(&bytes).expect("parse int_cond.air");
            assert_eq!(m.kernels.len(), 1);
            let k = &m.kernels[0];
            assert_eq!(k.name, "int_cond");
            assert_eq!(k.blocks.len(), 3);
            let dump = m.dump_ir();
            assert!(dump.contains("icmp"));
            assert!(dump.contains("br i1"));
            assert!(dump.contains("mul i32"));
            assert!(dump.contains("add i32"));
        }

        if let Ok(bytes) = std::fs::read(format!("{}/nvd-build/air-tests/barrier_vec3.air", home)) {
            let m = parse_air_module(&bytes).expect("parse barrier_vec3.air");
            assert_eq!(m.kernels.len(), 1);
            let k = &m.kernels[0];
            assert_eq!(k.name, "barrier_vec3");
            let dump = m.dump_ir();
            assert!(dump.contains("@air.wg.barrier"));
            assert!(dump.contains("@air.convert.f.f32.u.i32"));
            assert!(dump.contains("extractelement"));
        }
    }
}
