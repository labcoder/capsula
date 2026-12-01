use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use super::{LlamaError, check_environment, load_once};

fn names(list: &[&str]) -> impl Iterator<Item = OsString> {
    list.iter()
        .map(OsString::from)
        .collect::<Vec<_>>()
        .into_iter()
}

#[test]
fn any_llama_cpp_or_openmp_variable_refuses_the_load() {
    assert_eq!(
        check_environment(names(&["PATH", "LLAMACPP", "TEMP", "VULKAN_SDK"])),
        Ok(())
    );
    for set in [
        "GGML_BACKEND_PATH",
        "ggml_vk_visible_devices",
        "LLAMA_TRACE",
        "KMP_DUPLICATE_LIB_OK",
        "OMP_NUM_THREADS",
        "MTMD_DEBUG_EMBEDDINGS",
        "GGUF_X",
        "LIBOMP_NUM_HIDDEN_HELPER_THREADS",
        "INTEL_LIBITTNOTIFY64",
        "VK_ICD_FILENAMES",
    ] {
        assert_eq!(
            check_environment(names(&["PATH", set])),
            Err(LlamaError::Environment),
            "{set}"
        );
    }
}

#[test]
fn the_environment_is_checked_after_the_attempt_is_used_up() {
    let attempted = AtomicBool::new(false);
    let dir = Path::new("natives");
    assert_eq!(
        load_once(&attempted, names(&["PATH", "OMP_NUM_THREADS"]), dir).err(),
        Some(LlamaError::Environment)
    );
    assert_eq!(
        load_once(&attempted, names(&[]), dir).err(),
        Some(LlamaError::Again)
    );
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
#[test]
fn other_platforms_are_unsupported() {
    let refused = load_once(&AtomicBool::new(false), names(&[]), Path::new("natives"));
    assert_eq!(refused.err(), Some(LlamaError::Unsupported));
}

#[cfg(all(windows, target_arch = "x86_64"))]
mod windows {
    use std::fmt::Write as _;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;

    use kumochi_protocol::voice::NativeFile;
    use sha2::{Digest as _, Sha256};

    use super::super::native::{FILL, check_layout, check_loaded, pick};
    use super::super::{LlamaError, load_once, verify};
    use super::names;
    use crate::test_support::Scratch;

    const A: &[u8] = b"first library";
    const B: &[u8] = b"second library";

    fn pin(name: &'static str, bytes: &[u8]) -> NativeFile {
        let mut hex = String::new();
        for byte in Sha256::digest(bytes) {
            write!(hex, "{byte:02x}").expect("a String takes writes");
        }
        NativeFile {
            name,
            bytes: u64::try_from(bytes.len()).expect("a small file"),
            sha256: Box::leak(hex.into_boxed_str()),
        }
    }

    /// A natives folder holding `a.dll` and `ggml-cpu-x.dll` at their pins.
    fn folder(scratch: &Scratch) -> (PathBuf, [NativeFile; 2]) {
        let dir = scratch.dir().join("natives");
        fs::create_dir_all(&dir).expect("natives folder");
        fs::write(dir.join("a.dll"), A).expect("a.dll");
        fs::write(dir.join("ggml-cpu-x.dll"), B).expect("ggml-cpu-x.dll");
        (dir, [pin("a.dll", A), pin("ggml-cpu-x.dll", B)])
    }

    fn refused(dir: &Path, pins: &[NativeFile]) -> LlamaError {
        verify(dir, pins).expect_err("refused")
    }

    #[test]
    fn a_whole_pinned_folder_verifies() {
        let scratch = Scratch::trusted("llama-whole");
        let (dir, pins) = folder(&scratch);
        fs::write(dir.join("notes.txt"), b"not a library").expect("notes");
        assert!(verify(&dir, &pins).is_ok(), "only pinned libraries");
    }

    #[test]
    fn a_missing_library_refuses() {
        let scratch = Scratch::trusted("llama-missing");
        let (dir, pins) = folder(&scratch);
        fs::remove_file(dir.join("ggml-cpu-x.dll")).expect("removed");
        assert_eq!(refused(&dir, &pins), LlamaError::Missing);
    }

    #[test]
    fn a_library_of_the_wrong_size_or_hash_refuses() {
        let scratch = Scratch::trusted("llama-pin");
        let (dir, pins) = folder(&scratch);
        fs::write(dir.join("a.dll"), b"first library!").expect("longer");
        assert_eq!(refused(&dir, &pins), LlamaError::Pin, "size");
        fs::write(dir.join("a.dll"), b"first librarY").expect("same length");
        assert_eq!(refused(&dir, &pins), LlamaError::Pin, "hash");
    }

    #[test]
    fn any_other_library_in_the_folder_refuses() {
        for extra in ["ggml-foo.dll", "GGML-RPC.DLL", "other.dll"] {
            let scratch = Scratch::trusted("llama-extra");
            let (dir, pins) = folder(&scratch);
            fs::write(dir.join(extra), b"code").expect("extra");
            assert_eq!(refused(&dir, &pins), LlamaError::Extra, "{extra}");
        }
    }

    #[test]
    fn a_verified_library_cant_be_replaced_until_it_is_released() {
        let scratch = Scratch::trusted("llama-held");
        let (dir, pins) = folder(&scratch);
        let other = scratch.dir().join("other.dll");
        fs::write(&other, b"replacement").expect("replacement");
        let verified = verify(&dir, &pins).expect("verified");
        let target = dir.join("a.dll");
        assert!(fs::write(&target, b"rewritten").is_err(), "no writer");
        assert!(fs::rename(&other, &target).is_err(), "no replacement");
        assert!(fs::remove_file(&target).is_err(), "no deleter");
        assert!(
            fs::rename(&dir, scratch.dir().join("moved")).is_err(),
            "no folder rename"
        );
        drop(verified);
        fs::write(&target, b"rewritten").expect("released");
    }

    #[test]
    fn a_second_load_is_refused_even_after_a_failure() {
        let scratch = Scratch::trusted("llama-again");
        let dir = scratch.dir().join("natives");
        fs::create_dir_all(&dir).expect("natives folder");
        let attempted = AtomicBool::new(false);
        assert_eq!(
            load_once(&attempted, names(&[]), &dir).err(),
            Some(LlamaError::Missing)
        );
        assert_eq!(
            load_once(&attempted, names(&[]), &dir).err(),
            Some(LlamaError::Again)
        );
    }

    #[test]
    fn the_highest_positive_score_wins_and_the_first_wins_a_tie() {
        assert_eq!(pick([3, 7, 5]), Ok(1));
        assert_eq!(pick([4, 9, 9, 2]), Ok(1));
        assert_eq!(pick([0, -2, 1]), Ok(2));
        assert_eq!(pick([]), Err(LlamaError::NoCpu));
        assert_eq!(pick([0, 0]), Err(LlamaError::NoCpu));
        assert_eq!(pick([-1, -4]), Err(LlamaError::NoCpu));
    }

    #[test]
    fn a_pinned_name_loaded_from_another_folder_refuses() {
        let pins = [NativeFile {
            name: "kernel32.dll",
            bytes: 0,
            sha256: "",
        }];
        let scratch = Scratch::trusted("llama-conflict");
        assert_eq!(
            check_loaded(scratch.dir(), &pins),
            Err(LlamaError::Conflict)
        );
        let system = crate::platform::windows::system_dir().expect("system folder");
        assert_eq!(check_loaded(&system, &pins), Ok(()));
    }

    #[test]
    fn a_returned_structure_must_fill_exactly_its_mirror() {
        let mut written = [FILL; 16];
        written[..8].copy_from_slice(&[1, 0, 0, 0, 7, 0, 0, 0]);
        assert_eq!(check_layout(&written, 8, 4, &[0]), Ok(()));
        let mut past = written;
        past[8] = 0;
        assert_eq!(check_layout(&past, 8, 4, &[0]), Err(LlamaError::Layout));
        let mut short = [FILL; 16];
        short[..4].copy_from_slice(&[1, 0, 0, 0]);
        assert_eq!(check_layout(&short, 8, 4, &[0]), Err(LlamaError::Layout));
        let mut flag = written;
        flag[0] = 2;
        assert_eq!(check_layout(&flag, 8, 4, &[0]), Err(LlamaError::Layout));
    }

    /// Rez only: copies the real twenty from `VOICE_GPU_NATIVES`, loads them, binds every symbol and
    /// reads the GPU's memory. Don't run it while measuring.
    #[test]
    #[ignore = "Rez only: loads the pinned llama.cpp natives into this process"]
    fn measure_real_natives() {
        let source =
            PathBuf::from(std::env::var_os("VOICE_GPU_NATIVES").expect("set VOICE_GPU_NATIVES"));
        let scratch = Scratch::trusted("llama-real");
        let dir = scratch.dir().join("natives");
        fs::create_dir_all(&dir).expect("natives folder");
        for pin in kumochi_protocol::voice::GPU_NATIVE_FILES {
            fs::copy(source.join(pin.name), dir.join(pin.name)).expect("copied");
        }
        let natives = super::super::load(&dir).expect("the pinned natives load");
        let memory = natives.gpu_memory().expect("Rez has a discrete GPU");
        let (cpu, score) = natives.cpu;
        println!("gpu memory: {memory:?}; cpu variant: {cpu} scored {score}");
        assert!(0 < memory.free && memory.free <= memory.total, "{memory:?}");
        assert!(cpu.starts_with("ggml-cpu-"), "{cpu}");
        assert!(
            kumochi_protocol::voice::GPU_NATIVE_FILES
                .iter()
                .any(|pin| pin.name == cpu),
            "{cpu}"
        );
        assert!(score > 0, "{score}");
        let defaults = natives.defaults;
        println!(
            "model: n_gpu_layers {} split {} load {}; context: n_ctx {} n_batch {} embeddings {}",
            defaults.model.n_gpu_layers,
            defaults.model.split_mode,
            defaults.model.load_mode,
            defaults.context.n_ctx,
            defaults.context.n_batch,
            defaults.context.embeddings,
        );
        println!(
            "mtmd: use_gpu {} batch_max_tokens {}; gen: top_k {} top_p {} temp {} seed {}",
            defaults.mtmd.use_gpu,
            defaults.mtmd.batch_max_tokens,
            defaults.gen_audio.top_k,
            defaults.gen_audio.top_p,
            defaults.gen_audio.temp,
            defaults.gen_audio.seed,
        );
        assert_eq!(super::super::load(&dir).err(), Some(LlamaError::Again));
        // shortcut: the natives stay mapped until the process exits, so their copy stays in local app
        // data as `*-llama-real-*`; delete it by hand after a run.
        std::mem::forget(scratch);
    }
}
