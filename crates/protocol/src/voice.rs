//! The voice files Kumochi installs: each model file and native library, where it comes from, and
//! the size and SHA-256 it must have. The brain downloads and checks against this table, and
//! `cargo xtask voice-assets` links dev copies from it; nothing else lists these files.

use serde::{Deserialize, Serialize};

/// One of the parts a user installs separately. Append only: the tags travel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VoicePart {
    /// Parakeet TDT 0.6B v3 (int8), speech to text.
    SpeechInput,
    /// Phonon 31M (Q8) with the Juniper voice, text to speech.
    SpokenReplies,
    /// LFM3-Audio 2B (`Q4_K_M`) on the graphics card through llama.cpp's Vulkan build, text to
    /// speech. Dormant: nothing loads it yet, and the shell doesn't list it.
    SpokenRepliesGpu,
}

impl VoicePart {
    /// Every part, in the order the UI lists them.
    pub const ALL: [Self; 3] = [
        Self::SpeechInput,
        Self::SpokenReplies,
        Self::SpokenRepliesGpu,
    ];

    /// How many parts there are.
    pub const COUNT: usize = Self::ALL.len();

    /// The part's folder under [`MODELS_DIR`].
    pub const fn dir(self) -> &'static str {
        match self {
            Self::SpeechInput => "speech-input",
            Self::SpokenReplies => "spoken-replies",
            Self::SpokenRepliesGpu => "spoken-replies-gpu",
        }
    }

    /// The native libraries installed in the part's folder from [`GPU_NATIVE_ARCHIVE`].
    pub fn natives(self) -> &'static [NativeFile] {
        match self {
            Self::SpokenRepliesGpu => GPU_NATIVE_FILES,
            Self::SpeechInput | Self::SpokenReplies => &[],
        }
    }

    /// The part's files.
    pub fn files(self) -> impl Iterator<Item = &'static ModelFile> {
        MODEL_FILES.iter().filter(move |file| file.part == self)
    }
}

/// The models folder, under the [`crate::constants::DATA_DIR`] folder in `%LOCALAPPDATA%`.
pub const MODELS_DIR: &str = "models";

/// One model file, installed as `<MODELS_DIR>\<part dir>\<name>`.
#[derive(Debug)]
pub struct ModelFile {
    /// The part it belongs to.
    pub part: VoicePart,
    /// Its installed file name.
    pub name: &'static str,
    /// An immutable URL: a Hugging Face `resolve` URL at a pinned revision.
    pub url: &'static str,
    /// Its exact size.
    pub bytes: u64,
    /// Its SHA-256, lowercase hex.
    pub sha256: &'static str,
}

macro_rules! parakeet {
    ($file:literal) => {
        concat!("https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/resolve/2bda32ec70b097a55adaa07d9a7173915b43cc78/", $file)
    };
}
macro_rules! lfm3 {
    ($file:literal) => {
        concat!("https://huggingface.co/LiquidAI/LFM3-Audio-2B-GGUF/resolve/39670cb5c42e9c4bfe046519ba7ffbe47f9552ad/", $file)
    };
}
macro_rules! phonon {
    ($file:literal) => {
        concat!("https://huggingface.co/gradium/phonon-31m-en/resolve/92741c5b07d085ff840e26fea8ce43110b87852f/", $file)
    };
}

/// Every model file. Licenses and provenance are in `docs/development/voice.md`.
pub const MODEL_FILES: &[ModelFile] = &[
    ModelFile {
        part: VoicePart::SpeechInput,
        name: "encoder.int8.onnx",
        url: parakeet!("encoder.int8.onnx"),
        bytes: 652_184_281,
        sha256: "acfc2b4456377e15d04f0243af540b7fe7c992f8d898d751cf134c3a55fd2247",
    },
    ModelFile {
        part: VoicePart::SpeechInput,
        name: "decoder.int8.onnx",
        url: parakeet!("decoder.int8.onnx"),
        bytes: 11_845_275,
        sha256: "179e50c43d1a9de79c8a24149a2f9bac6eb5981823f2a2ed88d655b24248db4e",
    },
    ModelFile {
        part: VoicePart::SpeechInput,
        name: "joiner.int8.onnx",
        url: parakeet!("joiner.int8.onnx"),
        bytes: 6_355_277,
        sha256: "3164c13fc2821009440d20fcb5fdc78bff28b4db2f8d0f0b329101719c0948b3",
    },
    ModelFile {
        part: VoicePart::SpeechInput,
        name: "tokens.txt",
        url: parakeet!("tokens.txt"),
        bytes: 93_939,
        sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
    },
    ModelFile {
        part: VoicePart::SpokenReplies,
        name: "model.q8.gguf",
        url: phonon!("model.q8.gguf"),
        bytes: 64_512_352,
        sha256: "a7d9aad2cd6dc66473f24a08bc6d2939030ef4d751ef82349361fbef3272dbae",
    },
    ModelFile {
        part: VoicePart::SpokenReplies,
        name: "config.json",
        url: phonon!("config.json"),
        bytes: 4_634,
        sha256: "b5d0f88353638370d94035b7d73d7d6577c0554d78f8d7ecfd40490aae39ae85",
    },
    ModelFile {
        part: VoicePart::SpokenReplies,
        name: "tokenizer.json",
        url: phonon!("tokenizer.json"),
        bytes: 277_967,
        sha256: "691a00068fa7b989f2f3e5ae5daa2d1a5bb319f2d5360deafcfb19a8bb6e7936",
    },
    ModelFile {
        part: VoicePart::SpokenReplies,
        name: "juniper.safetensors",
        // Juniper's catalog id is its file name in gradium/phonon-voices.
        url: "https://huggingface.co/gradium/phonon-voices/resolve/0ee17205f254b5abc43b266c8a0f215565c352f7/voices/NIWIOv5vTi5eRMj8.safetensors",
        bytes: 256_136,
        sha256: "444378eb06b7c492b86e8fc7d13e4db1a3c0cf3e68891a960bf6f0a41a13ef35",
    },
    ModelFile {
        part: VoicePart::SpokenRepliesGpu,
        name: "LFM3-Audio-2B-Q4_K_M.gguf",
        url: lfm3!("LFM3-Audio-2B-Q4_K_M.gguf"),
        bytes: 1_099_626_016,
        sha256: "9a773289bd321ed879cd3a76545f6aca506e403851a45fb315420aee45625be2",
    },
    ModelFile {
        part: VoicePart::SpokenRepliesGpu,
        name: "mmproj-LFM3-Audio-2B-Q8_0.gguf",
        url: lfm3!("mmproj-LFM3-Audio-2B-Q8_0.gguf"),
        bytes: 303_811_840,
        sha256: "2b6648b1fd48af16aa0877b0592b144d15070783673e038a379fdbc51d40e365",
    },
];

/// One native library the brain loads at run time, pinned by name, size and hash.
#[derive(Debug)]
pub struct NativeFile {
    /// Its file name.
    pub name: &'static str,
    /// Its exact size.
    pub bytes: u64,
    /// Its SHA-256, lowercase hex, checked before it's loaded.
    pub sha256: &'static str,
}

/// The CPU runtime's whole import closure beyond Windows and the VC runtime, from
/// [`NATIVE_ARCHIVE_URL`]'s `lib` folder. The audit is in `docs/development/voice-natives.md`.
pub const NATIVE_FILES: &[NativeFile] = &[
    NativeFile {
        name: "sherpa-onnx-c-api.dll",
        bytes: 3_925_504,
        sha256: "cf49e9ab5bac5e2d177fe14ae070cc4f52c791490333252150a745f9d03c1111",
    },
    NativeFile {
        name: "onnxruntime.dll",
        bytes: 17_136_128,
        sha256: "422d776ab0e3218260f7f628fcb84606aaa5c21116f720c8619a6da5e0b2e0f9",
    },
];

/// The release archive [`NATIVE_FILES`] come from, which nothing downloads at run time.
pub const NATIVE_ARCHIVE_URL: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.1/sherpa-onnx-v2.0.1-win-x64-shared-MD-Release-lib.tar.bz2";

/// [`NATIVE_ARCHIVE_URL`]'s SHA-256, as GitHub's release page lists it.
pub const NATIVE_ARCHIVE_SHA256: &str =
    "c3c78220db8bebf97d5f932496165bb3897b163410427d7c021013439c80f183";

/// The llama.cpp release archive the GPU voice's natives come from. It's downloaded with that
/// part's weights, checked by size and hash, and deleted once [`GPU_NATIVE_FILES`] are out of it.
/// Unlike a Hugging Face revision, the release isn't immutable upstream: a replaced or removed asset
/// fails closed against this pin, and every GPU install fails until a new pin ships.
pub const GPU_NATIVE_ARCHIVE: ModelFile = ModelFile {
    part: VoicePart::SpokenRepliesGpu,
    name: "llama-b12774-bin-win-vulkan-x64.zip",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b12774/llama-b12774-bin-win-vulkan-x64.zip",
    bytes: 39_160_850,
    sha256: "d29a16265d26ef7598209caaf1a544cbfa6abe2858c24b0ce4ae6bff87a76f22",
};

/// The import closure of llama.cpp's multimodal library beyond Windows and the graphics driver's
/// `vulkan-1.dll`, each a top-level entry of [`GPU_NATIVE_ARCHIVE`]. Nothing else in it is
/// extracted. Every library but `libomp.dll` also needs the Visual C++ runtime: `MSVCP140.dll`,
/// `VCRUNTIME140.dll` and, for three of them, `VCRUNTIME140_1.dll`. The audit is in
/// `docs/development/voice-natives.md`.
pub const GPU_NATIVE_FILES: &[NativeFile] = &[
    NativeFile {
        name: "mtmd.dll",
        bytes: 3_052_032,
        sha256: "c03b6d1fc850d9a345cb4e554aaac2dc1b4cdc05ac1f819e07dac473a93aa70e",
    },
    NativeFile {
        name: "llama.dll",
        bytes: 4_271_104,
        sha256: "99cce170a625d228983c3fa7fc3429ffc41779c3f8839883611a5d57d27531bb",
    },
    NativeFile {
        name: "ggml.dll",
        bytes: 78_848,
        sha256: "3def3e6741d886efd04c541f27549000517f43ea27e87bd6dba4618d8c094657",
    },
    NativeFile {
        name: "ggml-base.dll",
        bytes: 849_920,
        sha256: "3a8cfdb34d404cb2ec844a184e857b60336de407ca018ec37b3c10882eb59a67",
    },
    NativeFile {
        name: "ggml-vulkan.dll",
        bytes: 44_961_280,
        sha256: "23d10ae741b1308edef82cf09129ce1591d661949b007014c2f8c83644e90597",
    },
    NativeFile {
        name: "libomp.dll",
        bytes: 856_064,
        sha256: "1e4222f195d84e7355109d778e751dfe3c085e42c947f7fe3d7853181329dd40",
    },
    NativeFile {
        name: "ggml-cpu-alderlake.dll",
        bytes: 1_502_720,
        sha256: "2246b3d61947cc77fc8c053bcd0015dfff39d1ebb38b9c7a75c40caec666fb53",
    },
    NativeFile {
        name: "ggml-cpu-cannonlake.dll",
        bytes: 1_737_728,
        sha256: "ef40121189b72020aec77e67a2388fec76088a9068b2ff2de0ac3ea2c06f2661",
    },
    NativeFile {
        name: "ggml-cpu-cascadelake.dll",
        bytes: 1_706_496,
        sha256: "581897158c338521d2d685c37f2fd194c6074eb444fc50b20f1f6527b0045a5d",
    },
    NativeFile {
        name: "ggml-cpu-cooperlake.dll",
        bytes: 1_715_712,
        sha256: "4f7f463c14f1ca6d16e8c6a2b2f957809b9e4be37c005918b2d97a3fb196111d",
    },
    NativeFile {
        name: "ggml-cpu-haswell.dll",
        bytes: 1_508_352,
        sha256: "f06fd1895b6b0af11fc0112f4d690aa317826261202d6aa891f17c6720e61c8e",
    },
    NativeFile {
        name: "ggml-cpu-icelake.dll",
        bytes: 1_715_200,
        sha256: "b0ea1fb51cce3cdc3c370109ee23c485e256b77f8326c7b8d29fc6c51cb3871a",
    },
    NativeFile {
        name: "ggml-cpu-ivybridge.dll",
        bytes: 1_376_768,
        sha256: "a1b2e99f4ee0c4028d29c7ae9e08773f5a5402a064f03fc503a143f8e38ea8aa",
    },
    NativeFile {
        name: "ggml-cpu-piledriver.dll",
        bytes: 1_371_136,
        sha256: "7a8191c82bd64fe1bcd0cc95675ba6af7094f07de07eb55192805515fedc5b0a",
    },
    NativeFile {
        name: "ggml-cpu-sandybridge.dll",
        bytes: 1_346_048,
        sha256: "a0fefbd9bb2ef138075bc012f5dd6c88fbe820898636b1fc14f1aca3bbe7ee03",
    },
    NativeFile {
        name: "ggml-cpu-sapphirerapids.dll",
        bytes: 1_994_752,
        sha256: "dd4947f2c500038444de4e2d202c3d54a9f10bbc3ca662351082cf910c3e4d19",
    },
    NativeFile {
        name: "ggml-cpu-skylakex.dll",
        bytes: 1_729_024,
        sha256: "13d486e0a15fd3d7523914435809595b9f808f6e188456e612874e2f40b037fd",
    },
    NativeFile {
        name: "ggml-cpu-sse42.dll",
        bytes: 968_704,
        sha256: "fe3ac0798aa2ffa711fc2ef5b62f2fdd701cf0a53f76df58b61c2bd7abffd9ca",
    },
    NativeFile {
        name: "ggml-cpu-x64.dll",
        bytes: 961_536,
        sha256: "9f2c6a8b87f24f03bbde96a50cbe6587e91752614b171ca505d6c7f92c06aba3",
    },
    NativeFile {
        name: "ggml-cpu-zen4.dll",
        bytes: 1_724_416,
        sha256: "85e8f1b7aff02fbfece3eea7cfa14ea076ff2862fd4805fee4eeb6b784a3f665",
    },
];

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{
        GPU_NATIVE_ARCHIVE, GPU_NATIVE_FILES, MODEL_FILES, NATIVE_ARCHIVE_SHA256, NATIVE_FILES,
        NativeFile, VoicePart,
    };

    fn is_sha256(hex: &str) -> bool {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }

    fn is_plain_name(name: &str) -> bool {
        !name.is_empty()
            && !name.starts_with('.')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
    }

    #[test]
    fn every_model_file_is_pinned_by_revision_size_and_hash() {
        let mut names = HashSet::new();
        for file in MODEL_FILES {
            assert!(is_sha256(file.sha256), "{} hash", file.name);
            assert!(file.bytes > 0, "{} size", file.name);
            assert!(
                is_plain_name(file.name),
                "{} is a plain file name",
                file.name
            );
            assert!(
                names.insert((file.part, file.name)),
                "{} is listed once",
                file.name
            );
            let rest = file
                .url
                .strip_prefix("https://huggingface.co/")
                .expect("models come from Hugging Face over HTTPS");
            let revision = rest
                .split("/resolve/")
                .nth(1)
                .and_then(|tail| tail.split('/').next())
                .expect("a resolve URL");
            assert!(
                revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()),
                "{} is pinned to a commit, not a branch",
                file.name
            );
        }
        for part in VoicePart::ALL {
            assert!(part.files().count() > 0, "{part:?} has files");
        }
    }

    #[test]
    fn every_part_is_in_all_in_tag_order() {
        for (tag, part) in VoicePart::ALL.into_iter().enumerate() {
            let tag = u8::try_from(tag).expect("a one-byte tag");
            assert_eq!(postcard::from_bytes::<VoicePart>(&[tag]), Ok(part));
        }
        let past = u8::try_from(VoicePart::ALL.len()).expect("a one-byte tag");
        assert!(
            postcard::from_bytes::<VoicePart>(&[past]).is_err(),
            "a part outside ALL"
        );
    }

    #[test]
    fn only_the_gpu_part_has_natives_and_they_come_from_a_pinned_archive() {
        let names = |files: &[NativeFile]| files.iter().map(|file| file.name).collect::<Vec<_>>();
        assert_eq!(
            names(VoicePart::SpokenRepliesGpu.natives()),
            names(GPU_NATIVE_FILES)
        );
        assert!(VoicePart::SpeechInput.natives().is_empty());
        assert!(VoicePart::SpokenReplies.natives().is_empty());
        assert_eq!(GPU_NATIVE_FILES.len(), 20);
        assert_eq!(GPU_NATIVE_ARCHIVE.part, VoicePart::SpokenRepliesGpu);
        assert!(is_sha256(GPU_NATIVE_ARCHIVE.sha256), "archive hash");
        assert_eq!(
            GPU_NATIVE_ARCHIVE.url,
            "https://github.com/ggml-org/llama.cpp/releases/download/b12774/llama-b12774-bin-win-vulkan-x64.zip"
        );
        assert!(is_plain_name(GPU_NATIVE_ARCHIVE.name), "archive name");
        let neighbours = VoicePart::SpokenRepliesGpu
            .files()
            .map(|file| file.name)
            .chain([GPU_NATIVE_ARCHIVE.name])
            .collect::<Vec<_>>();
        for native in GPU_NATIVE_FILES {
            assert!(
                !neighbours
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(native.name)),
                "{} shares a name with a model or the archive",
                native.name
            );
        }
    }

    #[test]
    fn every_native_file_is_pinned_by_size_and_hash() {
        check_natives(NATIVE_FILES);
        check_natives(GPU_NATIVE_FILES);
        assert!(is_sha256(NATIVE_ARCHIVE_SHA256), "archive hash");
    }

    fn check_natives(files: &[NativeFile]) {
        let mut names = HashSet::new();
        for file in files {
            assert!(is_sha256(file.sha256), "{} hash", file.name);
            assert!(file.bytes > 0, "{} size", file.name);
            assert!(
                is_plain_name(file.name),
                "{} is a plain file name",
                file.name
            );
            assert!(
                std::path::Path::new(file.name)
                    .extension()
                    .is_some_and(|ext| ext == "dll"),
                "{} is a DLL",
                file.name
            );
            assert!(names.insert(file.name), "{} is listed once", file.name);
        }
    }
}
