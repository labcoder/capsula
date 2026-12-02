//! The GPU voice's loaded model: the backbone from its verified handle, the audio projector, one
//! context and the voice. Freed in reverse when it drops; the natives stay loaded.

use std::ffi::{CStr, c_int};
use std::fs::File;
use std::io::{Seek as _, SeekFrom};
use std::mem::offset_of;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, IntoRawHandle as _};
use std::ptr::{null, null_mut};

use super::native::{
    CFile, Fns, GenAudioInfo, GenAudioInp, RawBitmap, RawContext, RawGen, RawModel, RawMtmd,
    checked_return,
};
use super::{Natives, Weights};
use crate::platform::ModelFiles;
use crate::platform::voice_wire::{LoadFailure, MAX_TEXT_BYTES, SpeakFailure};
use crate::platform::voice_worker::{Speaker, TEMPLATE_BYTES};

/// Tokens of context: the prompt, which decodes from position 0, then one position per audio frame.
/// A full context fails the Speak as a native failure, which uses the worker up, so the text's
/// bound is set to fit.
pub(crate) const CONTEXT: u32 = 1536;
/// Audio frames one Speak may decode: 375 for 30 s at 12.5 Hz, and 38 more, about 3 s, for frames
/// the codec holds back before the cap [guess].
const FRAMES: usize = 375 + 38;
// A token is never shorter than a byte, so the prompt's bytes bound its tokens.
#[expect(
    clippy::as_conversions,
    reason = "a u32 always fits a usize on x64, the one target this module builds for"
)]
const _: () = assert!(
    TEMPLATE_BYTES + MAX_TEXT_BYTES + FRAMES <= CONTEXT as usize,
    "the longest prompt and a whole segment fit the context"
);
/// The fastest output rate whose 30 s fits a stream's byte budget, `MAX_STREAM_BYTES`.
const MAX_RATE: u32 = 48_000;
/// Prompt tokens per step; the longest prompt, at most 1,123 tokens, takes three.
const BATCH: u32 = 512;
/// Every layer on the GPU, as llama-tts's `-ngl 999`.
const LAYERS: i32 = 999;
/// `LLAMA_SPLIT_MODE_NONE`: the whole model on one device.
const ONE_DEVICE: c_int = 0;
/// `MTMD_GEN_AUDIO_TYPE_LFM3A` at b12774.
const LFM3A: c_int = 4;
/// The voice the prompt names, which the projector must list.
const VOICE: &CStr = c"female";
/// `_O_RDONLY`.
const READ_ONLY: c_int = 0;
/// `MTMD_HELPER_GEN_AUDIO_OUTTYPE_PCM`: F32 samples.
const PCM: c_int = 0;
/// `LLAMA_TOKEN_NULL`: the LFM3-Audio pipeline speaks from the hidden state alone and ignores
/// the token while it's in audio mode (b12774 `tools/mtmd/mtmd-helper-gen.cpp` lines 2045-2049).
const NO_TOKEN: i32 = -1;

/// A loaded voice. Neither `Send` nor `Sync`, like the natives it borrows.
pub(crate) struct Voice<'n> {
    fns: &'n Fns,
    file: *mut CFile,
    model: *mut RawModel,
    mtmd: *mut RawMtmd,
    context: *mut RawContext,
    speaker: *mut RawBitmap,
    generator: *mut RawGen,
    input: GenAudioInp,
    /// The hidden state the next frame is generated from; null once the speech has ended.
    state: *const f32,
    /// The last window's samples, copied out of the generator.
    window: Vec<f32>,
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

impl Speaker for Voice<'_> {
    fn rate(&self) -> u32 {
        self.rate
    }

    /// Clears the context, sets the input with the checkpoint's own sampling and decodes the
    /// prompt. There's no llama sampler chain: the LFM3-Audio pipeline takes only the temperature
    /// from the input, the checkpoint's when it's below zero, and the rest from
    /// `mtmd_gen_inp_default` (b12774 `tools/mtmd/mtmd-helper-gen.cpp` lines 1974-1979), which reads
    /// the projector's `clip.gen.audio.sampling.*` keys (`tools/mtmd/mtmd.cpp` lines 3393-3402):
    /// temperature 1, top-k 128, repeat penalty 1.1 over 4,096 in the pinned projector.
    fn start(&mut self, prompt: &str) -> Result<(), SpeakFailure> {
        self.state = null();
        // SAFETY: `context` is live; its memory lives as long as it does.
        let memory = unsafe { (self.fns.memory)(self.context) };
        if memory.is_null() {
            return Err(SpeakFailure::Native);
        }
        // SAFETY: `memory` is the live context's; nothing else runs on it now.
        unsafe { (self.fns.memory_clear)(memory, true) };
        let mut input = self.input;
        input.stream = true;
        input.prompt = prompt.as_ptr().cast();
        input.prompt_len = prompt.len();
        input.out_type = PCM;
        // SAFETY: `generator` is live and `input` is the checked defaults with the prompt, which
        // set_input copies before it returns, and two plain fields set.
        if unsafe { (self.fns.gen_set_input)(self.generator, &raw const input) } != 0 {
            return Err(SpeakFailure::Native);
        }
        loop {
            // SAFETY: `generator` is live with its input set, and `BATCH` is the context's batch.
            match unsafe { (self.fns.gen_step_prompt)(self.generator, BATCH.cast_signed()) } {
                0 => break,
                left if left < 0 => return Err(SpeakFailure::Native),
                _ => {}
            }
        }
        // SAFETY: `context` is live and the prompt's last position was decoded with its output.
        self.state = unsafe { (self.fns.embeddings_ith)(self.context, -1) };
        if self.state.is_null() {
            return Err(SpeakFailure::Native);
        }
        Ok(())
    }

    /// One frame, then the audio it made: a whole window, an empty one while the codec holds
    /// samples back, or the last one with the codec's tail once the voice stops.
    fn window(&mut self) -> Result<Option<&[f32]>, SpeakFailure> {
        if self.state.is_null() {
            return Ok(None);
        }
        let (mut next, mut stop) = (null(), false);
        // SAFETY: `generator` is live with its prompt decoded, `state` is the hidden state the last call
        // returned, valid until this one, and both outputs are writable.
        if unsafe {
            (self.fns.gen_step)(
                self.generator,
                NO_TOKEN,
                self.state,
                &raw mut next,
                &raw mut stop,
            )
        } != 0
        {
            return Err(SpeakFailure::Native);
        }
        self.state = if stop { null() } else { next };
        // SAFETY: `generator` is live.
        if self.state.is_null() && unsafe { (self.fns.gen_flush)(self.generator) } != 0 {
            return Err(SpeakFailure::Native);
        }
        let (mut rate, mut data, mut len) = (0, null(), 0);
        // SAFETY: `generator` is live, the outputs are writable and the sample count is optional.
        let got = unsafe {
            (self.fns.gen_output)(
                self.generator,
                &raw mut rate,
                &raw mut data,
                &raw mut len,
                null_mut(),
            )
        };
        if got != 0 || u32::try_from(rate) != Ok(self.rate) || (len > 0 && data.is_null()) {
            return Err(SpeakFailure::Native);
        }
        let bytes = if len == 0 {
            &[]
        } else {
            // SAFETY: get_output returned `len` bytes at `data`, checked non-null, valid until the
            // next call on `generator`; they're copied out below.
            unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) }
        };
        let (samples, partial) = bytes.as_chunks::<4>();
        if !partial.is_empty() {
            return Err(SpeakFailure::Native);
        }
        self.window.clear();
        self.window
            .extend(samples.iter().map(|sample| f32::from_ne_bytes(*sample)));
        Ok(Some(&self.window))
    }
}

impl Drop for Voice<'_> {
    fn drop(&mut self) {
        // Each pointer is null or the live object its constructor returned, freed once here, the
        // speaker and context before the projector and model they came from, the stream last.
        if !self.generator.is_null() {
            // SAFETY: as above, for `mtmd_helper_gen_audio_free`.
            unsafe { (self.fns.gen_free)(self.generator) };
        }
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
            generator: null_mut(),
            input: self.defaults.gen_audio,
            state: null(),
            window: Vec::new(),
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
            .filter(|rate| (1..=MAX_RATE).contains(rate))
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
        // The prompt names the voice and LFM3-Audio ignores a speaker reference (b12774
        // `tools/mtmd/mtmd-helper-gen.cpp` lines 1933-1936), so this lookup only checks that the
        // projector lists `female`.
        // SAFETY: `mtmd` is live and `VOICE` is NUL-terminated; a new bitmap or null comes back.
        voice.speaker = unsafe { (self.fns.voice)(voice.mtmd, VOICE.as_ptr()) };
        if voice.speaker.is_null() {
            return Err(LoadFailure::Voice);
        }
        // SAFETY: `context` and `mtmd` are live and outlive the generator, which drops first.
        voice.generator = unsafe { (self.fns.gen_init)(voice.context, voice.mtmd) };
        if voice.generator.is_null() {
            return Err(LoadFailure::Context);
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
