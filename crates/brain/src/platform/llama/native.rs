//! The pinned llama.cpp natives, loaded by explicit path, and ggml's device API.
//!
//! Every library and the registry in ggml.dll that points into them stays loaded until the
//! process exits, which is how the worker unloads: nothing here is freed but the CPU variants that
//! lost the score. Signatures are copied by hand from the b12774 headers.

use std::ffi::{c_char, c_int, c_void};
use std::mem;
use std::path::Path;

use kumochi_protocol::voice::NativeFile;

use super::{LlamaError, Verified};
use crate::platform::windows::{Library, RawExport, missing_dependency, modules};

/// ggml's `GGML_BACKEND_DEVICE_TYPE_GPU`: a discrete device with its own memory.
const DEVICE_GPU: c_int = 1;

macro_rules! opaque {
    ($($name:ident),*) => { $(
        #[derive(Debug)]
        pub(crate) enum $name {}
    )* };
}
opaque!(RawDevice, RawReg);

/// `ggml_log_callback`.
pub(crate) type LogCallback = unsafe extern "C-unwind" fn(c_int, *const c_char, *mut c_void);

/// The libraries whose exports [`Fns`] takes.
struct Libraries {
    ggml: Library,
    base: Library,
    llama: Library,
    mtmd: Library,
}

macro_rules! table {
    ($($field:ident: $library:ident $symbol:literal fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        /// The closed table of the C functions the worker calls, each the declaration of the export
        /// named beside it.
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
    log_set: llama c"llama_log_set" fn(Option<LogCallback>, *mut c_void);
    mtmd_log_set: mtmd c"mtmd_log_set" fn(Option<LogCallback>, *mut c_void);
    helper_log_set: mtmd c"mtmd_helper_log_set" fn(Option<LogCallback>, *mut c_void);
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
    /// The free and total memory of the first discrete GPU ggml reports, if any.
    pub(crate) fn gpu_memory(&self) -> Option<Memory> {
        // SAFETY: `ggml_backend_dev_count(void)`; the registry is populated.
        let count = unsafe { (self.fns.dev_count)() };
        (0..count).find_map(|index| {
            // SAFETY: `index` is below the count just read.
            let device = unsafe { (self.fns.dev_get)(index) };
            // SAFETY: `device` is a registered device, checked non-null first.
            if device.is_null() || unsafe { (self.fns.dev_type)(device) } != DEVICE_GPU {
                return None;
            }
            let (mut free, mut total) = (0, 0);
            // SAFETY: `device` is a registered device and both outputs are writable.
            unsafe { (self.fns.dev_memory)(device, &raw mut free, &raw mut total) };
            Some(Memory {
                free: u64::try_from(free).ok()?,
                total: u64::try_from(total).ok()?,
            })
        })
    }
}

/// Logging goes nowhere: llama.cpp would print prompts and model details to standard error.
extern "C-unwind" fn quiet(_: c_int, _: *const c_char, _: *mut c_void) {}

/// Loads the natives `_verified` holds in `dir`, which stay held until this returns. Refuses if
/// any pinned name is loaded from elsewhere, before or after. Each library is loaded by full path
/// in dependency order with the system folder as the only search path, so imports among the pins
/// bind to the modules already loaded and every other import comes from the system folder. Then it
/// chooses the CPU variant, silences logging and registers ggml-vulkan and the variant.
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
    };
    let fns = Fns::resolve(&libraries)?;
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
    } = libraries;
    for library in [omp, base, ggml, llama, mtmd, vulkan, cpu] {
        mem::forget(library);
    }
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
    // call may run before this function returns.
    // SAFETY: `llama_backend_init(void)`, once, after the backends are registered.
    unsafe { (fns.backend_init)() };
    Ok(Natives {
        fns,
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
