//! The pinned llama.cpp natives, loaded by explicit path, and the C API the voice worker calls.
//!
//! Every library and the registry in ggml.dll that points into them stays loaded until the
//! process exits, which is how the worker unloads: nothing here is freed but the CPU variants that
//! lost the score. Signatures and structures are copied by hand from the b12774 headers.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::{self, offset_of};
use std::path::Path;

use kumochi_protocol::voice::NativeFile;

use super::{LlamaError, Verified};
use crate::platform::windows::{Library, RawExport, missing_dependency, modules, system_dir};

/// ggml's `GGML_BACKEND_DEVICE_TYPE_GPU`: a discrete device with its own memory.
const DEVICE_GPU: c_int = 1;
/// Bytes past each mirror that a default's call must leave alone.
const SLACK: usize = 64;
pub(super) const FILL: u8 = 0xA5;

macro_rules! opaque {
    ($($name:ident),*) => { $(
        #[derive(Debug)]
        pub(crate) enum $name {}
    )* };
}
opaque!(
    RawModel, RawContext, RawMemory, RawSampler, RawMtmd, RawBitmap, RawGen, RawDevice, RawReg,
    CFile
);

/// `ggml_log_callback`.
pub(crate) type LogCallback = unsafe extern "C-unwind" fn(c_int, *const c_char, *mut c_void);

/// `struct llama_model_params`.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub(crate) struct ModelParams {
    pub(crate) devices: *mut *mut RawDevice,
    pub(crate) tensor_buft_overrides: *const c_void,
    pub(crate) n_gpu_layers: i32,
    pub(crate) split_mode: c_int,
    pub(crate) load_mode: c_int,
    pub(crate) lazy_mode: c_int,
    pub(crate) main_gpu: i32,
    pub(crate) tensor_split: *const f32,
    pub(crate) progress_callback: *const c_void,
    pub(crate) progress_callback_user_data: *mut c_void,
    pub(crate) kv_overrides: *const c_void,
    pub(crate) vocab_only: bool,
    pub(crate) check_tensors: bool,
    pub(crate) use_extra_bufts: bool,
    pub(crate) no_host: bool,
    pub(crate) no_alloc: bool,
    pub(crate) load_mtp: bool,
}
const _: () = assert!(
    size_of::<ModelParams>() == 80 && align_of::<ModelParams>() == 8,
    "llama_model_params on x64 is 80 bytes, aligned to 8"
);

/// `struct llama_context_params`.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub(crate) struct ContextParams {
    pub(crate) n_ctx: u32,
    pub(crate) n_batch: u32,
    pub(crate) n_ubatch: u32,
    pub(crate) n_seq_max: u32,
    pub(crate) n_rs_seq: u32,
    pub(crate) n_outputs_max: u32,
    pub(crate) n_outputs_max_per_seq: u32,
    pub(crate) n_threads: i32,
    pub(crate) n_threads_batch: i32,
    pub(crate) ctx_type: c_int,
    pub(crate) rope_scaling_type: c_int,
    pub(crate) pooling_type: c_int,
    pub(crate) attention_type: c_int,
    pub(crate) flash_attn_type: c_int,
    pub(crate) rope_freq_base: f32,
    pub(crate) rope_freq_scale: f32,
    pub(crate) yarn_ext_factor: f32,
    pub(crate) yarn_attn_factor: f32,
    pub(crate) yarn_beta_fast: f32,
    pub(crate) yarn_beta_slow: f32,
    pub(crate) yarn_orig_ctx: u32,
    pub(crate) cb_eval: *const c_void,
    pub(crate) cb_eval_user_data: *mut c_void,
    pub(crate) type_k: c_int,
    pub(crate) type_v: c_int,
    pub(crate) moe_cache_size: usize,
    pub(crate) moe_cache_cpu_share: f32,
    pub(crate) abort_callback: *const c_void,
    pub(crate) abort_callback_data: *mut c_void,
    pub(crate) embeddings: bool,
    pub(crate) offload_kqv: bool,
    pub(crate) no_perf: bool,
    pub(crate) op_offload: bool,
    pub(crate) swa_full: bool,
    pub(crate) kv_unified: bool,
    pub(crate) samplers: *mut c_void,
    pub(crate) n_samplers: usize,
    pub(crate) ctx_other: *mut RawContext,
}
const _: () = assert!(
    size_of::<ContextParams>() == 176 && align_of::<ContextParams>() == 8,
    "llama_context_params on x64 is 176 bytes, aligned to 8"
);

/// `struct llama_sampler_chain_params`, returned in a register.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub(crate) struct ChainParams {
    pub(crate) no_perf: bool,
}
const _: () = assert!(
    size_of::<ChainParams>() == 1 && align_of::<ChainParams>() == 1,
    "llama_sampler_chain_params on x64 is 1 bytes, aligned to 1"
);

/// `struct mtmd_context_params`.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub(crate) struct MtmdParams {
    pub(crate) use_gpu: bool,
    pub(crate) device: *mut RawDevice,
    pub(crate) print_timings: bool,
    pub(crate) n_threads: c_int,
    pub(crate) image_marker: *const c_char,
    pub(crate) media_marker: *const c_char,
    pub(crate) flash_attn_type: c_int,
    pub(crate) warmup: bool,
    pub(crate) image_min_tokens: c_int,
    pub(crate) image_max_tokens: c_int,
    pub(crate) cb_eval: *const c_void,
    pub(crate) cb_eval_user_data: *mut c_void,
    pub(crate) batch_max_tokens: i32,
    pub(crate) progress_callback: *const c_void,
    pub(crate) progress_callback_user_data: *mut c_void,
}
const _: () = assert!(
    size_of::<MtmdParams>() == 96 && align_of::<MtmdParams>() == 8,
    "mtmd_context_params on x64 is 96 bytes, aligned to 8"
);

/// `struct mtmd_helper_gen_audio_inp`.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub(crate) struct GenAudioInp {
    pub(crate) stream: bool,
    pub(crate) seq_id: i32,
    pub(crate) prompt: *const c_char,
    pub(crate) prompt_len: usize,
    pub(crate) n_past: i32,
    pub(crate) out_mode: c_int,
    pub(crate) speaker_ref: *mut RawBitmap,
    pub(crate) speaker_ref_text: *const c_char,
    pub(crate) lang: *const c_char,
    pub(crate) top_k: i32,
    pub(crate) top_p: f32,
    pub(crate) temp: f32,
    pub(crate) seed: u32,
    pub(crate) speed: f32,
    pub(crate) loudness: f32,
    pub(crate) cfg_scale: f32,
    pub(crate) flow_steps: i32,
    pub(crate) out_type: c_int,
}
const _: () = assert!(
    size_of::<GenAudioInp>() == 96 && align_of::<GenAudioInp>() == 8,
    "mtmd_helper_gen_audio_inp on x64 is 96 bytes, aligned to 8"
);

/// `struct mtmd_gen_audio_info`, read through [`checked_return`] since it's returned by value.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub(crate) struct GenAudioInfo {
    pub(crate) kind: c_int,
    pub(crate) sample_rate: i32,
    pub(crate) n_channels: i32,
    pub(crate) model_variant: *const c_char,
    pub(crate) n_voices: i32,
}
const _: () = assert!(
    size_of::<GenAudioInfo>() == 32 && align_of::<GenAudioInfo>() == 8,
    "mtmd_gen_audio_info on x64 is 32 bytes, aligned to 8"
);

/// The libraries whose exports [`Fns`] takes.
struct Libraries {
    ggml: Library,
    base: Library,
    llama: Library,
    mtmd: Library,
    ucrt: Library,
}

macro_rules! table {
    ($($field:ident: $library:ident $symbol:literal fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        /// The closed table of the C functions the worker calls, each the declaration of the export
        /// named beside it.
        #[expect(dead_code, reason = "the voice worker calls these")]
        pub(crate) struct Fns {
            $(pub(crate) $field: unsafe extern "C-unwind" fn($($arg),*) $(-> $ret)?,)*
        }

        impl Fns {
            fn resolve(libraries: &Libraries) -> Result<Self, LlamaError> {
                Ok(Self { $($field: {
                    let raw = libraries.$library.export($symbol).ok_or(LlamaError::Symbol)?;
                    // SAFETY: the field's type is the export's C declaration in the b12774 headers.
                    unsafe {
                        mem::transmute::<RawExport, unsafe extern "C-unwind" fn($($arg),*) $(-> $ret)?>(raw)
                    }
                },)* })
            }
        }
    };
}

table! {
    backend_register: ggml c"ggml_backend_register" fn(*mut RawReg);
    dev_count: ggml c"ggml_backend_dev_count" fn() -> usize;
    dev_get: ggml c"ggml_backend_dev_get" fn(usize) -> *mut RawDevice;
    dev_type: base c"ggml_backend_dev_type" fn(*mut RawDevice) -> c_int;
    dev_memory: base c"ggml_backend_dev_memory" fn(*mut RawDevice, *mut usize, *mut usize);
    backend_init: llama c"llama_backend_init" fn();
    backend_free: llama c"llama_backend_free" fn();
    log_set: llama c"llama_log_set" fn(Option<LogCallback>, *mut c_void);
    model_load: llama c"llama_model_load_from_file_ptr" fn(*mut CFile, ModelParams) -> *mut RawModel;
    model_free: llama c"llama_model_free" fn(*mut RawModel);
    context_init: llama c"llama_init_from_model" fn(*mut RawModel, ContextParams) -> *mut RawContext;
    context_free: llama c"llama_free" fn(*mut RawContext);
    n_batch: llama c"llama_n_batch" fn(*const RawContext) -> u32;
    embeddings_ith: llama c"llama_get_embeddings_ith" fn(*mut RawContext, i32) -> *mut f32;
    memory: llama c"llama_get_memory" fn(*const RawContext) -> *mut RawMemory;
    memory_clear: llama c"llama_memory_clear" fn(*mut RawMemory, bool);
    chain_init: llama c"llama_sampler_chain_init" fn(ChainParams) -> *mut RawSampler;
    chain_add: llama c"llama_sampler_chain_add" fn(*mut RawSampler, *mut RawSampler);
    top_k: llama c"llama_sampler_init_top_k" fn(i32) -> *mut RawSampler;
    top_p: llama c"llama_sampler_init_top_p" fn(f32, usize) -> *mut RawSampler;
    temp: llama c"llama_sampler_init_temp" fn(f32) -> *mut RawSampler;
    dist: llama c"llama_sampler_init_dist" fn(u32) -> *mut RawSampler;
    sample: llama c"llama_sampler_sample" fn(*mut RawSampler, *mut RawContext, i32) -> i32;
    accept: llama c"llama_sampler_accept" fn(*mut RawSampler, i32);
    sampler_free: llama c"llama_sampler_free" fn(*mut RawSampler);
    mtmd_log_set: mtmd c"mtmd_log_set" fn(Option<LogCallback>, *mut c_void);
    helper_log_set: mtmd c"mtmd_helper_log_set" fn(Option<LogCallback>, *mut c_void);
    mtmd_init: mtmd c"mtmd_init_from_file" fn(*const c_char, *const RawModel, MtmdParams) -> *mut RawMtmd;
    mtmd_free: mtmd c"mtmd_free" fn(*mut RawMtmd);
    audio_info: mtmd c"mtmd_gen_audio_get_info" fn(*mut u8, *const RawMtmd) -> *mut u8;
    voice_name: mtmd c"mtmd_gen_audio_voice_name" fn(*const RawMtmd, i32) -> *const c_char;
    voice: mtmd c"mtmd_gen_audio_get_voice" fn(*const RawMtmd, *const c_char) -> *mut RawBitmap;
    bitmap_free: mtmd c"mtmd_bitmap_free" fn(*mut RawBitmap);
    gen_init: mtmd c"mtmd_helper_gen_audio_init" fn(*mut RawContext, *mut RawMtmd) -> *mut RawGen;
    gen_free: mtmd c"mtmd_helper_gen_audio_free" fn(*mut RawGen);
    gen_reset: mtmd c"mtmd_helper_gen_audio_reset" fn(*mut RawGen);
    gen_max_frames: mtmd c"mtmd_helper_gen_audio_max_frames" fn(*const RawGen) -> i32;
    gen_set_input: mtmd c"mtmd_helper_gen_audio_set_input" fn(*mut RawGen, *const GenAudioInp) -> i32;
    gen_step_prompt: mtmd c"mtmd_helper_gen_audio_step_prompt" fn(*mut RawGen, i32) -> i32;
    gen_step: mtmd c"mtmd_helper_gen_audio_step_gen" fn(*mut RawGen, i32, *const f32, *mut *const f32, *mut bool) -> i32;
    gen_output: mtmd c"mtmd_helper_gen_audio_get_output" fn(*mut RawGen, *mut i32, *mut *const c_char, *mut usize, *mut i64) -> i32;
    gen_flush: mtmd c"mtmd_helper_gen_audio_flush" fn(*mut RawGen) -> i32;
    open_handle: ucrt c"_open_osfhandle" fn(isize, c_int) -> c_int;
    fdopen: ucrt c"_fdopen" fn(c_int, *const c_char) -> *mut CFile;
    fclose: ucrt c"fclose" fn(*mut CFile) -> c_int;
    close: ucrt c"_close" fn(c_int) -> c_int;
}

/// The checked defaults of each structure passed by value, as the loaded DLLs report them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Defaults {
    pub(crate) model: ModelParams,
    pub(crate) context: ContextParams,
    pub(crate) chain: ChainParams,
    pub(crate) mtmd: MtmdParams,
    pub(crate) gen_audio: GenAudioInp,
}

/// A device's memory in bytes, as ggml reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Memory {
    pub(crate) free: u64,
    pub(crate) total: u64,
}

/// The loaded natives: llama.cpp's backend is initialized, ggml-vulkan and one CPU variant are
/// registered, and logging goes nowhere. Neither `Send` nor `Sync`: it stays on the worker's
/// thread.
pub(crate) struct Natives {
    pub(crate) fns: Fns,
    pub(crate) defaults: Defaults,
    /// The CPU variant that won and its score.
    pub(crate) cpu: (&'static str, c_int),
    _not_send: std::marker::PhantomData<*const ()>,
}

impl std::fmt::Debug for Natives {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Natives").finish_non_exhaustive()
    }
}

impl Natives {
    /// The first discrete GPU ggml reports, if any: the one the voice loads onto and measures.
    pub(crate) fn gpu(&self) -> Option<*mut RawDevice> {
        // SAFETY: `ggml_backend_dev_count(void)`; the registry is populated.
        let count = unsafe { (self.fns.dev_count)() };
        (0..count).find_map(|index| {
            // SAFETY: `index` is below the count just read.
            let device = unsafe { (self.fns.dev_get)(index) };
            // SAFETY: `device` is a registered device, checked non-null first.
            (!device.is_null() && unsafe { (self.fns.dev_type)(device) } == DEVICE_GPU)
                .then_some(device)
        })
    }

    /// The free and total memory of [`Natives::gpu`], if any.
    pub(crate) fn gpu_memory(&self) -> Option<Memory> {
        let device = self.gpu()?;
        let (mut free, mut total) = (0, 0);
        // SAFETY: `device` is a registered device and both outputs are writable.
        unsafe { (self.fns.dev_memory)(device, &raw mut free, &raw mut total) };
        Some(Memory {
            free: u64::try_from(free).ok()?,
            total: u64::try_from(total).ok()?,
        })
    }
}

/// Logging goes nowhere: llama.cpp would print prompts and model details to standard error.
extern "C-unwind" fn quiet(_: c_int, _: *const c_char, _: *mut c_void) {}

/// Loads the natives `_verified` holds in `dir`, which stay held until this returns. Refuses if
/// any pinned name is loaded from elsewhere, before or after. Each library is loaded by full path
/// in dependency order with the system folder as the only search path, so imports among the pins
/// bind to the modules already loaded and every other import comes from the system folder. Then it
/// chooses the CPU variant, checks every structure passed by value, silences logging and registers
/// ggml-vulkan and the variant.
pub(super) fn load(
    dir: &Path,
    pins: &[NativeFile],
    _verified: Verified,
) -> Result<Natives, LlamaError> {
    check_loaded(dir, pins)?;
    let open = |name: &str| {
        Library::load(&dir.join(name)).map_err(|error| {
            if missing_dependency(&error) {
                LlamaError::Dependency
            } else {
                LlamaError::Load
            }
        })
    };
    let omp = open("libomp.dll")?;
    let base = open("ggml-base.dll")?;
    let ggml = open("ggml.dll")?;
    let llama = open("llama.dll")?;
    let mtmd = open("mtmd.dll")?;
    let vulkan = open("ggml-vulkan.dll")?;
    let (name, score, cpu) = best_cpu(pins, open)?;
    check_loaded(dir, pins)?;
    let libraries = Libraries {
        ggml,
        base,
        llama,
        mtmd,
        ucrt: system_dir()
            .and_then(|system| Library::load(&system.join("ucrtbase.dll")))
            .map_err(|_| LlamaError::Dependency)?,
    };
    let fns = Fns::resolve(&libraries)?;
    let defaults = defaults(&libraries)?;
    let init = |backend: &Library| {
        let init = backend
            .export(c"ggml_backend_init")
            .ok_or(LlamaError::Symbol)?;
        // SAFETY: a ggml backend library's `ggml_backend_reg_t ggml_backend_init(void)`.
        Ok(unsafe {
            mem::transmute::<RawExport, unsafe extern "C-unwind" fn() -> *mut RawReg>(init)
        })
    };
    let inits = [init(&vulkan)?, init(&cpu)?];
    let Libraries {
        ggml,
        base,
        llama,
        mtmd,
        ucrt,
    } = libraries;
    for library in [omp, base, ggml, llama, mtmd, ucrt, vulkan, cpu] {
        mem::forget(library);
    }
    // stdout is the voice worker's reply pipe: `llama_log_set` also sets ggml's logger (b12774
    // `src/llama-impl.cpp` `llama_log_set`), and mtmd and its helper keep their own.
    // SAFETY: `llama_log_set` takes a callback that ignores its arguments and a null user pointer.
    unsafe { (fns.log_set)(Some(quiet), std::ptr::null_mut()) };
    // SAFETY: as above, for `mtmd_log_set`.
    unsafe { (fns.mtmd_log_set)(Some(quiet), std::ptr::null_mut()) };
    // SAFETY: as above, for `mtmd_helper_log_set`.
    unsafe { (fns.helper_log_set)(Some(quiet), std::ptr::null_mut()) };
    for init in inits {
        // SAFETY: takes nothing; every library was kept loaded for the process above.
        let reg = unsafe { init() };
        if reg.is_null() {
            return Err(LlamaError::Register);
        }
        // SAFETY: `reg` is the live registration its library just returned.
        unsafe { (fns.backend_register)(reg) };
    }
    // Registration comes first: with no backend registered, `llama_backend_init`,
    // `llama_supports_gpu_offload` and `llama_supports_rpc` call `ggml_backend_load_all`, which loads
    // every `ggml-*.dll` in the executable's folder and the working directory as code. So no llama
    // call that touches ggml's registry may run before this function returns; the default-parameter
    // functions [`defaults`] calls are plain initializers at b12774, to be re-read on a pin change.
    // SAFETY: `llama_backend_init(void)`, once, after the backends are registered.
    unsafe { (fns.backend_init)() };
    Ok(Natives {
        fns,
        defaults,
        cpu: (name, score),
        _not_send: std::marker::PhantomData,
    })
}

/// Refuses when a module named like one of `pins` is loaded from anywhere but `dir`: Windows
/// binds an import to a loaded module of that name whatever folder it came from. Modules the
/// Vulkan loader brings in from the driver store aren't pins and aren't checked.
pub(super) fn check_loaded(dir: &Path, pins: &[NativeFile]) -> Result<(), LlamaError> {
    for path in modules().map_err(|_| LlamaError::Load)? {
        let Some(name) = path
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
        else {
            continue;
        };
        let expected = dir.join(&name).to_string_lossy().to_lowercase();
        if pins.iter().any(|pin| pin.name == name)
            && path.to_string_lossy().to_lowercase() != expected
        {
            return Err(LlamaError::Conflict);
        }
    }
    Ok(())
}

/// Every CPU variant in `pins` with its `ggml_backend_score`, keeping the one [`pick`] chooses and
/// freeing the rest. A variant that fails to load fails the whole load.
fn best_cpu(
    pins: &[NativeFile],
    open: impl Fn(&str) -> Result<Library, LlamaError>,
) -> Result<(&'static str, c_int, Library), LlamaError> {
    let mut variants = Vec::new();
    for pin in pins.iter().filter(|pin| pin.name.starts_with("ggml-cpu-")) {
        let library = open(pin.name)?;
        let score = library
            .export(c"ggml_backend_score")
            .ok_or(LlamaError::Symbol)?;
        // SAFETY: a ggml CPU variant's `int ggml_backend_score(void)`.
        let score =
            unsafe { mem::transmute::<RawExport, unsafe extern "C-unwind" fn() -> c_int>(score) };
        // SAFETY: takes nothing and only reads the processor's features.
        variants.push((pin.name, unsafe { score() }, library));
    }
    let index = pick(variants.iter().map(|(_, score, _)| *score))?;
    Ok(variants.swap_remove(index))
}

/// The index of the highest score above zero, the first on a tie, as `ggml_backend_load_best`
/// chooses. None above zero is `NoCpu`.
pub(super) fn pick(scores: impl IntoIterator<Item = c_int>) -> Result<usize, LlamaError> {
    let mut best: Option<(usize, c_int)> = None;
    for (index, score) in scores.into_iter().enumerate() {
        if score > 0 && best.is_none_or(|(_, top)| score > top) {
            best = Some((index, score));
        }
    }
    best.map(|(index, _)| index).ok_or(LlamaError::NoCpu)
}

/// Each by-value structure's defaults, read through [`checked_return`], and the documented ones
/// compared.
fn defaults(libraries: &Libraries) -> Result<Defaults, LlamaError> {
    let hidden = |library: &Library, symbol: &CStr| {
        let raw = library.export(symbol).ok_or(LlamaError::Symbol)?;
        // SAFETY: on x64 Windows a function returning a structure wider than eight bytes takes the
        // caller's buffer as a hidden first argument and returns it; these take no others.
        Ok(unsafe {
            mem::transmute::<RawExport, unsafe extern "C-unwind" fn(*mut u8) -> *mut u8>(raw)
        })
    };
    let call = |f: unsafe extern "C-unwind" fn(*mut u8) -> *mut u8| {
        // SAFETY: `buffer` is writable for the mirror's size plus [`SLACK`].
        move |buffer: *mut u8| unsafe { f(buffer) }
    };
    let bools = (offset_of!(ModelParams, vocab_only)..=offset_of!(ModelParams, load_mtp))
        .collect::<Vec<_>>();
    let call_model = call(hidden(&libraries.llama, c"llama_model_default_params")?);
    // SAFETY: `llama_model_default_params` returns a `ModelParams` through its hidden pointer, its
    // bools run from `vocab_only` to `load_mtp`, and its other fields take any bits.
    let model: ModelParams =
        unsafe { checked_return(offset_of!(ModelParams, load_mtp), &bools, call_model) }?;
    let bools = (offset_of!(ContextParams, embeddings)..=offset_of!(ContextParams, kv_unified))
        .collect::<Vec<_>>();
    let call_context = call(hidden(&libraries.llama, c"llama_context_default_params")?);
    // SAFETY: `llama_context_default_params` returns a `ContextParams` through its hidden pointer,
    // its bools run from `embeddings` to `kv_unified`, and its other fields take any bits.
    let context: ContextParams =
        unsafe { checked_return(offset_of!(ContextParams, ctx_other), &bools, call_context) }?;
    let bools = [
        offset_of!(MtmdParams, use_gpu),
        offset_of!(MtmdParams, print_timings),
        offset_of!(MtmdParams, warmup),
    ];
    let call_mtmd = call(hidden(&libraries.mtmd, c"mtmd_context_params_default")?);
    // SAFETY: `mtmd_context_params_default` returns an `MtmdParams` through its hidden pointer, its
    // three bools are listed, and its other fields take any bits.
    let mtmd: MtmdParams = unsafe {
        checked_return(
            offset_of!(MtmdParams, progress_callback_user_data),
            &bools,
            call_mtmd,
        )
    }?;
    let call_gen = call(hidden(
        &libraries.mtmd,
        c"mtmd_helper_gen_audio_inp_default",
    )?);
    // SAFETY: `mtmd_helper_gen_audio_inp_default` returns a `GenAudioInp` through its hidden
    // pointer, `stream` is its one bool, and its other fields take any bits.
    let gen_audio: GenAudioInp = unsafe {
        checked_return(
            offset_of!(GenAudioInp, out_type),
            &[offset_of!(GenAudioInp, stream)],
            call_gen,
        )
    }?;
    let chain = libraries
        .llama
        .export(c"llama_sampler_chain_default_params")
        .ok_or(LlamaError::Symbol)?;
    // SAFETY: a one-byte structure comes back in a register; it's read as its byte.
    let chain = unsafe { mem::transmute::<RawExport, unsafe extern "C-unwind" fn() -> u8>(chain) };
    // SAFETY: takes nothing.
    let chain = match unsafe { chain() } {
        0 => ChainParams { no_perf: false },
        1 => ChainParams { no_perf: true },
        _ => return Err(LlamaError::Layout),
    };
    let documented = mtmd.batch_max_tokens == 1024
        && gen_audio.seed == u32::MAX
        && gen_audio.speed.to_bits() == 1.0_f32.to_bits()
        && gen_audio.loudness.to_bits() == 0
        && gen_audio.cfg_scale.to_bits() == 0
        && gen_audio.flow_steps == 0
        && gen_audio.speaker_ref.is_null();
    if !documented {
        return Err(LlamaError::Layout);
    }
    Ok(Defaults {
        model,
        context,
        chain,
        mtmd,
        gen_audio,
    })
}

/// Reads a structure the DLL returns by value through `call`, which passes the buffer as the
/// hidden return pointer. The buffer starts filled with [`FILL`] and is [`SLACK`] bytes longer
/// than `T`. The DLL's structure is taken to be exactly `T` only when the call returns the buffer,
/// leaves every byte past `T` alone and writes `T`'s last field, which starts at `last`; each
/// `bools` offset must hold 0 or 1.
///
/// # Safety
///
/// `call` must call an export that returns a `T` through its hidden pointer, `bools` must list the
/// offset of every bool in `T`, and every other field of `T` must take any bits.
pub(crate) unsafe fn checked_return<T: Copy>(
    last: usize,
    bools: &[usize],
    call: impl FnOnce(*mut u8) -> *mut u8,
) -> Result<T, LlamaError> {
    const {
        assert!(
            align_of::<T>() <= 8,
            "the buffer is aligned for eight bytes"
        );
    };
    let size = size_of::<T>();
    let mut buffer = vec![u64::from_ne_bytes([FILL; 8]); (size + SLACK).div_ceil(8)];
    let start = buffer.as_mut_ptr().cast::<u8>();
    if call(start) != start {
        return Err(LlamaError::Layout);
    }
    let bytes = buffer
        .iter()
        .flat_map(|word| word.to_ne_bytes())
        .collect::<Vec<_>>();
    check_layout(&bytes, size, last, bools)?;
    // SAFETY: the DLL wrote a whole `T` at the start of `buffer`, aligned for eight bytes, every
    // bool in it holds 0 or 1 by the caller's list, and its other fields take any bits.
    Ok(unsafe { start.cast::<T>().read() })
}

/// Refuses `bytes`, a buffer that started as [`FILL`], unless a structure of `size` bytes was
/// written into its start and nothing past it: the field at `last` must have changed, every byte
/// past `size` must not, and each `bools` offset must hold 0 or 1.
pub(super) fn check_layout(
    bytes: &[u8],
    size: usize,
    last: usize,
    bools: &[usize],
) -> Result<(), LlamaError> {
    if bytes[size..].iter().any(|&byte| byte != FILL)
        || bytes[last..size].iter().all(|&byte| byte == FILL)
        || bools.iter().any(|&at| bytes[at] > 1)
    {
        return Err(LlamaError::Layout);
    }
    Ok(())
}
