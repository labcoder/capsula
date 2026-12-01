//! The GPU voice's loaded model: the backbone from its verified handle, the audio projector, one
//! context and the voice. Freed in reverse when it drops; the natives stay loaded.

use std::ffi::{CStr, c_int};
use std::fs::File;
use std::io::{Seek as _, SeekFrom};
use std::mem::offset_of;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, IntoRawHandle as _};
use std::ptr::null_mut;

use super::native::{
    CFile, Fns, GenAudioInfo, RawBitmap, RawContext, RawModel, RawMtmd, checked_return,
};
use super::{Natives, Weights};
use crate::platform::ModelFiles;
use crate::platform::voice_wire::LoadFailure;

/// Tokens of context: a prompt of up to about 1,000 tokens (the template, the voice and up to
/// 4 KiB of text) plus 375 audio frames, 30 s at 12.5 Hz, and a margin [guess].
pub(crate) const CONTEXT: u32 = 1536;
/// Prompt tokens per step, so the whole prompt goes in one.
const BATCH: u32 = 512;
/// Every layer on the GPU, as llama-tts's `-ngl 999`.
const LAYERS: i32 = 999;
/// `LLAMA_SPLIT_MODE_NONE`: the whole model on one device.
const ONE_DEVICE: c_int = 0;
/// `MTMD_GEN_AUDIO_TYPE_LFM3A` at b12774.
const LFM3A: c_int = 4;
/// The one voice the GPU voice speaks with.
const VOICE: &CStr = c"female";
/// `_O_RDONLY`.
const READ_ONLY: c_int = 0;

/// A loaded voice. Neither `Send` nor `Sync`, like the natives it borrows.
pub(crate) struct Voice<'n> {
    fns: &'n Fns,
    file: *mut CFile,
    model: *mut RawModel,
    mtmd: *mut RawMtmd,
    context: *mut RawContext,
    speaker: *mut RawBitmap,
    rate: u32,
    _held: ModelFiles,
}

impl std::fmt::Debug for Voice<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Voice")
            .field("rate", &self.rate)
            .finish_non_exhaustive()
    }
}

impl Voice<'_> {
    /// The PCM output rate, in Hz.
    pub(crate) const fn rate(&self) -> u32 {
        self.rate
    }
}

impl Drop for Voice<'_> {
    fn drop(&mut self) {
        // Each pointer is null or the live object its constructor returned, freed once here, the
        // speaker and context before the projector and model they came from, the stream last.
        if !self.speaker.is_null() {
            // SAFETY: as above, for `mtmd_bitmap_free`.
            unsafe { (self.fns.bitmap_free)(self.speaker) };
        }
        if !self.context.is_null() {
            // SAFETY: as above, for `llama_free`.
            unsafe { (self.fns.context_free)(self.context) };
        }
        if !self.mtmd.is_null() {
            // SAFETY: as above, for `mtmd_free`.
            unsafe { (self.fns.mtmd_free)(self.mtmd) };
        }
        if !self.model.is_null() {
            // SAFETY: as above, for `llama_model_free`.
            unsafe { (self.fns.model_free)(self.model) };
        }
        if !self.file.is_null() {
            // SAFETY: as above, for `fclose`, which also closes the descriptor and its handle.
            unsafe { (self.fns.fclose)(self.file) };
        }
    }
}

impl Natives {
    /// Loads the backbone through its verified handle, the projector by its held name, one
    /// context and the voice, stopping at the first failure. Whatever was made is freed then.
    pub(crate) fn open_voice(&self, weights: Weights) -> Result<Voice<'_>, LoadFailure> {
        let Weights {
            mut backbone,
            projector,
            held,
        } = weights;
        let mut voice = Voice {
            fns: &self.fns,
            file: null_mut(),
            model: null_mut(),
            mtmd: null_mut(),
            context: null_mut(),
            speaker: null_mut(),
            rate: 0,
            _held: held,
        };
        backbone
            .seek(SeekFrom::Start(0))
            .map_err(|_| LoadFailure::Model)?;
        voice.file = self.c_file(backbone).ok_or(LoadFailure::Model)?;
        // Only the device admission and the spill check measure: llama would split the layers
        // across every discrete GPU, and mtmd would pick its own.
        let device = self.gpu().ok_or(LoadFailure::NoGpu)?;
        let mut devices = [device, null_mut()];
        let mut model = self.defaults.model;
        model.devices = devices.as_mut_ptr();
        model.split_mode = ONE_DEVICE;
        model.main_gpu = 0;
        model.n_gpu_layers = LAYERS;
        // SAFETY: `file` is an open `FILE*` at the backbone's start; `devices` is a null-ended
        // list that llama copies during the call; the rest are the checked defaults.
        voice.model = unsafe { (self.fns.model_load)(voice.file, model) };
        if voice.model.is_null() {
            return Err(LoadFailure::Model);
        }
        let mut mtmd = self.defaults.mtmd;
        mtmd.use_gpu = true;
        mtmd.device = device;
        // SAFETY: `projector` is a NUL-terminated UTF-8 path, `model` is live, `device` is
        // registered, and the rest are the checked defaults.
        voice.mtmd = unsafe { (self.fns.mtmd_init)(projector.as_ptr(), voice.model, mtmd) };
        if voice.mtmd.is_null() {
            return Err(LoadFailure::Projector);
        }
        let mtmd = voice.mtmd;
        // SAFETY: `buffer` is the hidden return pointer and `mtmd` is live.
        let call = |buffer| unsafe { (self.fns.audio_info)(buffer, mtmd) };
        // SAFETY: `mtmd_gen_audio_get_info` returns its structure through the hidden pointer, the
        // mirror has no bool, and its integers and pointer take any bits.
        let info = unsafe {
            checked_return::<GenAudioInfo>(offset_of!(GenAudioInfo, n_voices), &[], call)
        }
        .map_err(|_| LoadFailure::Projector)?;
        if info.kind != LFM3A || info.n_channels != 1 {
            return Err(LoadFailure::Projector);
        }
        voice.rate = u32::try_from(info.sample_rate)
            .ok()
            .filter(|rate| *rate > 0)
            .ok_or(LoadFailure::Projector)?;
        let mut context = self.defaults.context;
        context.n_ctx = CONTEXT;
        context.n_batch = BATCH;
        context.n_ubatch = BATCH;
        context.embeddings = true;
        // SAFETY: `model` is live and the params are the checked defaults with plain fields set.
        voice.context = unsafe { (self.fns.context_init)(voice.model, context) };
        if voice.context.is_null() {
            return Err(LoadFailure::Context);
        }
        // SAFETY: `mtmd` is live and `VOICE` is NUL-terminated; a new bitmap or null comes back.
        voice.speaker = unsafe { (self.fns.voice)(voice.mtmd, VOICE.as_ptr()) };
        if voice.speaker.is_null() {
            return Err(LoadFailure::Voice);
        }
        Ok(voice)
    }

    /// Hands `file`'s handle to the C runtime the natives use, as a read-only binary `FILE*`.
    fn c_file(&self, file: File) -> Option<*mut CFile> {
        let raw = isize::try_from(file.as_raw_handle().addr()).ok()?;
        let handle = file.into_raw_handle();
        // SAFETY: `raw` is the open file handle owned here; on success the descriptor owns it.
        let fd = unsafe { (self.fns.open_handle)(raw, READ_ONLY) };
        if fd < 0 {
            // SAFETY: the descriptor wasn't made, so the handle is still owned here and closes once.
            drop(unsafe { File::from_raw_handle(handle) });
            return None;
        }
        // SAFETY: `fd` is the descriptor just made and the mode is NUL-terminated.
        let stream = unsafe { (self.fns.fdopen)(fd, c"rb".as_ptr()) };
        if stream.is_null() {
            // SAFETY: `fd` wasn't taken by a stream, so it's closed once here with its handle.
            unsafe { (self.fns.close)(fd) };
            return None;
        }
        Some(stream)
    }
}
