// SPDX-License-Identifier: MIT
//! Offline, linked NIR/NAK tests. Run with bash userspace/air/bridge/build.sh --test-nir.
use nvd_air::nir_ffi::{
    InterpolateAt, Interpolation, NakCompiledShader, NakCompiler, Scalar, Slot, Stage,
};

// Inspect every view after dropping both the shader and its compiler.
fn check(bin: NakCompiledShader, stage: Stage) {
    let info = bin.info().unwrap();
    assert_eq!(info.stage, stage as u32);
    assert_eq!(info.sm, 75);
    assert!(info.num_instrs > 0);
    assert!(!bin.code().is_empty());
    assert!(bin.asm().is_some_and(|s| !s.is_empty()));
    if stage == Stage::Compute {
        assert_eq!(info.local_size, [8, 4, 1]);
    } else {
        assert!(info.sph.iter().any(|&word| word != 0));
    }
    eprintln!(
        "{stage:?} SM{}  {} bytes  {} instructions",
        info.sm,
        bin.code().len(),
        info.num_instrs
    );
}

#[test]
fn compute() {
    let compiler = NakCompiler::new().unwrap();
    let shader = compiler
        .build(Stage::Compute, "write_id", |b| {
            b.set_workgroup_size([8, 4, 1]);
            let id = b.global_invocation_id(32);
            let x = b.channel(id, 0);
            let base = b.load_buffer_addr(0);
            let stride = b.imm_uint(4);
            let offset = b.alu("imul", &[x, stride]).unwrap();
            let offset = b.convert(offset, Scalar::Uint, Scalar::Uint, 64);
            let address = b.alu("iadd", &[base, offset]).unwrap();
            b.store_global(address, x, 4, false);
            Ok(())
        })
        .unwrap();
    let bin = shader.compile(true).unwrap();
    drop(compiler);
    check(bin, Stage::Compute);
}

#[test]
fn vertex() {
    let compiler = NakCompiler::new().unwrap();
    let shader = compiler
        .build(Stage::Vertex, "passthrough", |b| {
            b.set_next_stage(Stage::Fragment);
            let pos = b.load_input(Slot::Attribute(0), 0, 4, Scalar::Float);
            b.store_output(Slot::Position, 0, Scalar::Float, pos, 0xf);
            let varying = b.load_output(Slot::Position, 0, 4, Scalar::Float);
            b.store_output(Slot::Varying(0), 0, Scalar::Float, varying, 0xf);
            Ok(())
        })
        .unwrap();
    let bin = shader.compile(true).unwrap();
    drop(compiler);
    check(bin, Stage::Vertex);
}

#[test]
fn fragment() {
    let compiler = NakCompiler::new().unwrap();
    let mut shader = compiler
        .build(Stage::Fragment, "gradient", |b| {
            let color = b.load_interpolated_input(
                Slot::Varying(0),
                0,
                4,
                Interpolation::Smooth,
                InterpolateAt::Pixel,
            );
            let dx = b.ddx(color);
            let dy = b.ddy(color);
            let gradient = b.alu("fadd", &[dx, dy]).unwrap();
            b.store_output(Slot::Color(0), 0, Scalar::Float, gradient, 0xf);
            let coord = b.frag_coord();
            let depth = b.channel(coord, 2);
            b.store_output(Slot::Depth, 0, Scalar::Float, depth, 1);
            Ok(())
        })
        .unwrap();
    shader.preprocess();
    shader.optimize();
    shader.lower_before_linking();
    let bin = shader.compile(true).unwrap();
    drop(compiler);
    assert!(bin.info().unwrap().writes_depth);
    check(bin, Stage::Fragment);
}

#[test]
fn sample_shading_and_partial_writes() {
    let compiler = NakCompiler::new().unwrap();
    let shader = compiler
        .build(Stage::Fragment, "sample_color", |b| {
            let xy = b.load_interpolated_input(
                Slot::Varying(0),
                0,
                2,
                Interpolation::NoPerspective,
                InterpolateAt::Sample,
            );
            let padded = b.resize(xy, 4, 0);
            assert_eq!(padded.components(), 4);
            b.store_output(Slot::Color(0), 0, Scalar::Float, padded, 0x3);
            let zw = b.load_output(Slot::Color(0), 0, 2, Scalar::Float);
            b.store_output(Slot::Color(0), 2, Scalar::Float, zw, 0x3);
            Ok(())
        })
        .unwrap();
    let bin = shader.compile(false).unwrap();
    drop(compiler);
    assert!(bin.info().unwrap().uses_sample_shading);
    assert!(bin.asm().is_none());
    assert!(!bin.code().is_empty());
}

#[test]
fn mps_image_f7h() {
    use nvd_air::{
        metallib::Metallib,
        pipeline::{compile_sm75, Options},
    };
    let file="/System/Library/Frameworks/MetalPerformanceShaders.framework/Frameworks/MPSImage.framework/Resources/default.metallib";
    let bytes = match std::fs::read(file) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("Skipping F7H: MPSImage is unavailable");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    let lib = Metallib::parse(&bytes).unwrap();
    let Some(entry) = lib.entry_by_name("F7H") else {
        eprintln!("Skipping F7H: entry absent");
        return;
    };
    let bin = compile_sm75(
        entry.bitcode,
        Some("F7H"),
        Stage::Compute,
        &Options {
            want_nak_asm: true,
            ..Default::default()
        },
    )
    .unwrap();
    let asm = bin.asm.unwrap();
    eprintln!(
        "F7H SM{}  {} bytes  {} instructions  {} bytes scratch",
        bin.info.sm,
        bin.sass.len(),
        bin.info.num_instrs,
        bin.info.slm_size
    );
    assert_eq!(bin.info.slm_size, 0);
    assert_eq!(asm.matches("tex.2d.").count(), 5);
    assert_eq!(asm.matches("sust.").count(), 1);
    assert!(asm.contains("0x100002"));
    assert!(!bin.samples_texture_0);
}
