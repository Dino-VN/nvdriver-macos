// SPDX-License-Identifier: MIT
//! Offline SM75 pipeline. Mesa objects never escape this call.
use crate::{
    cfg::Cfg,
    lower_air, metadata, nir_ffi as nir, parser, preflight,
    specialize::{self, FunctionConstantValue, LinkedFunction},
};
use std::sync::Mutex;

#[derive(Default)]
pub struct Options<'a> {
    pub workgroup_size: [u32; 3],
    pub threadgroup_lengths: &'a [u32],
    pub function_constants: &'a [FunctionConstantValue<'a>],
    pub linked_functions: &'a [LinkedFunction<'a>],
    pub want_nak_asm: bool,
    pub dump_nir: bool,
}

pub struct Compiled {
    pub sass: Vec<u8>,
    pub asm: Option<String>,
    pub info: nir::NakShaderInfo,
    pub buffer_binding_mask: u32,
    pub vertex_attributes: u32,
    pub float_attributes: u32,
    pub samples_texture_0: bool,
}

impl From<nir::Error> for String {
    fn from(e: nir::Error) -> Self {
        format!("Mesa NIR/NAK: {e:?}")
    }
}

pub fn compile_sm75(
    bytes: &[u8],
    name: Option<&str>,
    stage: nir::Stage,
    opts: &Options<'_>,
) -> Result<Compiled, String> {
    let mut module =
        parser::parse_air_module(bytes).map_err(|e| format!("AIR parse error: {e}"))?;
    let md = metadata::parse_air_metadata(bytes).map_err(|e| format!("AIR metadata: {e}"))?;
    let k = module
        .kernels
        .iter_mut()
        .find(|k| name.is_none_or(|n| n.is_empty() || n == k.name))
        .ok_or_else(|| {
            format!(
                "entry '{}' not found in AIR module",
                name.unwrap_or_default()
            )
        })?;
    let ep = md.for_kernel(k).ok_or("missing AIR reflection")?;
    let (ir_stage, checked_stage) = match stage {
        nir::Stage::Compute => (0, preflight::Stage::Compute),
        nir::Stage::Vertex => (1, preflight::Stage::Vertex),
        nir::Stage::Fragment => (2, preflight::Stage::Fragment),
    };
    if k.stage != ir_stage {
        return Err("AIR entry stage does not match the requested shader stage".into());
    }
    crate::lower_texture::fold_sample_wrapper(bytes, k, ep, &md.function_constants)?;
    specialize::specialize_kernel(
        bytes,
        k,
        &md.function_constants,
        opts.function_constants,
        opts.linked_functions,
    )?;
    let device = preflight::Device::default();
    preflight::validate_entry(k, device, Some(ep)).map_err(|e| e.to_string())?;
    let plan = Cfg::from_air(&k.blocks)
        .map_err(|e| format!("invalid AIR CFG: {e:?}"))?
        .structurize();
    let mut sizes = preflight::ShaderInfo::default();
    if stage == nir::Stage::Compute {
        let default_x = ep.max_total_threads_per_threadgroup.unwrap_or(64).min(64);
        let defaults = ep.workgroup_size.unwrap_or([default_x, 1, 1]);
        let wg = std::array::from_fn(|i| match opts.workgroup_size[i] {
            0 => defaults[i],
            v => v,
        });
        sizes.workgroup = Some(wg);
        preflight::validate_shader(device, checked_stage, &sizes, false)
            .map_err(|e| e.to_string())?;
        if ep.workgroup_size.is_some_and(|fixed| fixed != wg)
            || ep
                .max_total_threads_per_threadgroup
                .is_some_and(|max| wg.iter().product::<u32>() > max)
        {
            return Err("workgroup size conflicts with AIR metadata".into());
        }
    }
    // Serialize the Mesa GLSL singleton and NAK compiler lifetime across C callers.
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let compiler = nir::NakCompiler::new()?;
    let mut bindings = lower_air::Bindings::default();
    let mut shader = compiler.try_build(stage, &k.name, |b| -> Result<(), String> {
        if let Some(wg) = sizes.workgroup {
            b.set_workgroup_size(wg.map(|v| v as u16));
        }
        if stage == nir::Stage::Vertex {
            b.set_next_stage(nir::Stage::Fragment);
        }
        if stage == nir::Stage::Fragment && ep.early_fragment_tests {
            b.set_early_fragment_tests();
        }
        bindings = lower_air::emit(b, k, ep, &plan, opts.threadgroup_lengths)?;
        sizes.shared_bytes = bindings.shared;
        sizes.scratch_bytes = bindings.scratch;
        preflight::validate_shader(device, checked_stage, &sizes, false)
            .map_err(|e| e.to_string())?;
        b.set_memory(sizes.shared_bytes as u16, sizes.scratch_bytes);
        Ok(())
    })?;
    shader.lower_vars_to_ssa();
    shader.preprocess();
    if stage == nir::Stage::Compute {
        shader.lower_compute_system_values(&nir::LowerComputeOptions {
            lower_local_invocation_index: true,
            ..Default::default()
        });
    }
    shader.optimize();
    shader.lower_before_linking();
    if opts.dump_nir {
        shader.print();
    }
    let bin = shader.compile(opts.want_nak_asm)?;
    let info = bin.info()?;
    if info.sm != 75
        || info.stage != stage as u32
        || bin.code().is_empty()
        || !bin.code().len().is_multiple_of(16)
    {
        return Err("invalid SM75 NAK binary".into());
    }
    Ok(Compiled {
        sass: bin.code().to_vec(),
        asm: bin.asm().map(str::to_owned),
        info,
        buffer_binding_mask: bindings.buffers,
        vertex_attributes: bindings.vertex_attributes,
        float_attributes: bindings.float_attributes,
        samples_texture_0: bindings.sampled,
    })
}
