//! Presenting a frame to a compositor surface: a swap chain of two buffers and the multisample
//! image every draw resolves from. A failure that leaves an image or a submission in doubt
//! poisons the process, and so does a device lost with a surface configured and work in flight,
//! at the surface's release; drawing stays off until the app restarts. A device lost at rest
//! gives its surface back (docs/development/render.md).

use std::{
    fmt, mem,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

use super::{Built, Drawn, FORMAT, Gpu, GpuFailure, SAMPLES, View, scoped};
use crate::stage::{
    FrameBuf,
    platform::{self, Visual},
};

/// Non-blocking polls a release makes, a millisecond apart, about 2 s, for the counted work to
/// retire.
const POLLS: u32 = 2_000;
/// Frames queued ahead of the compositor, so Direct3D 12 keeps two buffers.
const LATENCY: u32 = 1;
/// Bytes a surface requests a pixel: four samples, then two buffers, of four bytes each.
const PIXEL_BYTES: u64 = 4 * 4 + 2 * 4;
const _: () = assert!(SAMPLES == 4, "the pixel charge counts four samples");

/// Set once in the process and never cleared.
static POISONED: AtomicBool = AtomicBool::new(false);

/// Turns every GPU call off for the process and pins `device` and `queue`, so wgpu-core's
/// destructors for them never run, whatever is dropped later.
pub(super) fn poison(device: &wgpu::Device, queue: &wgpu::Queue) {
    // shortcut: a poison keeps drawing off until restart; OSC-1344 would contain it to a process.
    POISONED.store(true, Ordering::Release);
    mem::forget(device.clone());
    mem::forget(queue.clone());
}

pub(super) fn poisoned() -> bool {
    POISONED.load(Ordering::Acquire)
}

/// A configured compositor surface and the multisample image its draws resolve from. Hand it
/// back with [`Gpu::release_surface`]: one dropped instead forgets its swap chain and poisons,
/// since a drop can't prove the GPU is done with it.
pub struct Surface {
    gpu: u64,
    raw: Option<wgpu::Surface<'static>>,
    samples: wgpu::TextureView,
    size: [u32; 2],
    bytes: u64,
    device: wgpu::Device,
    queue: wgpu::Queue,
}

impl Surface {
    /// Width and height in pixels.
    pub fn size(&self) -> [u32; 2] {
        self.size
    }

    fn poison(&self) {
        poison(&self.device, &self.queue);
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        if let Some(surface) = self.raw.take() {
            mem::forget(surface);
            self.poison();
        }
    }
}

/// Its size only.
impl fmt::Debug for Surface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Surface")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// What a release did with its surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Released {
    /// Every counted submission had retired, on a device still there or one lost at rest: the
    /// surface and its image are dropped and their charge is back.
    Dropped,
    /// Poisoned, the device lost with work in flight, or work still out after the last poll: the
    /// surface is forgotten, its charge kept, and the process poisoned.
    Forgotten,
}

impl Gpu {
    /// A surface on `visual` of `size` pixels, presenting first in first out a frame behind
    /// the compositor and charged 24 bytes a pixel. No image is ever asked of one whose
    /// configure failed: it is dropped here, never acquired, viewed or submitted to.
    ///
    /// # Errors
    /// [`GpuFailure::Poisoned`]; [`GpuFailure::Lost`]; [`GpuFailure::Size`] for a zero side
    /// or one past the device's limit; [`GpuFailure::Budget`] past the budget;
    /// [`GpuFailure::NoDevice`] when the adapter can't present `Bgra8Unorm` with
    /// premultiplied alpha in order; [`GpuFailure::Refused`] when wgpu refuses the surface.
    /// Nothing is charged then.
    pub(crate) fn surface(
        &mut self,
        visual: &Visual,
        size: [u32; 2],
    ) -> Result<Surface, GpuFailure> {
        let most = self.device.limits().max_texture_dimension_2d;
        if size.iter().any(|side| *side == 0 || *side > most) {
            return Err(GpuFailure::Size);
        }
        self.configure(visual, size)
    }

    /// [`Gpu::surface`] past its checks, so a test can have core refuse a configure.
    pub(crate) fn configure(
        &mut self,
        visual: &Visual,
        size: [u32; 2],
    ) -> Result<Surface, GpuFailure> {
        self.usable()?;
        let [width, height] = size;
        let bytes = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|pixels| pixels.checked_mul(PIXEL_BYTES))
            .ok_or(GpuFailure::Budget)?;
        let surface = platform::surface(&self.instance, visual).ok_or(GpuFailure::Refused)?;
        let can = surface.get_capabilities(&self.adapter);
        if !can.formats.contains(&FORMAT)
            || !can
                .alpha_modes
                .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
            || !can.present_modes.contains(&wgpu::PresentMode::Fifo)
        {
            return Err(GpuFailure::NoDevice);
        }
        self.reserve(bytes)?;
        self.hand();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: FORMAT,
            width,
            height,
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: LATENCY,
            alpha_mode: wgpu::CompositeAlphaMode::PreMultiplied,
            view_formats: Vec::new(),
        };
        let made = scoped(&self.device, || {
            surface.configure(&self.device, &config);
            self.device
                .create_texture(&wgpu::TextureDescriptor {
                    label: None,
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: SAMPLES,
                    dimension: wgpu::TextureDimension::D2,
                    format: FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        });
        let samples = self
            .live()
            .and(made)
            .inspect_err(|_| self.budget.refund(bytes))?;
        self.surfaces += 1;
        Ok(Surface {
            gpu: self.id,
            raw: Some(surface),
            samples,
            size,
            bytes,
            device: self.device.clone(),
            queue: self.queue.clone(),
        })
    }
}

impl Gpu {
    /// Stages `frame`'s records, takes the surface's next image, draws every picture of `frame`
    /// into it as [`Gpu::draw`] does and presents it. The image never leaves this call.
    ///
    /// # Errors
    /// [`GpuFailure::Poisoned`] once poisoned, and for any failure that leaves the image or a
    /// submission in doubt, which poisons; before work, [`GpuFailure::Lost`], and
    /// [`GpuFailure::Mismatch`] for a surface of another device or as a draw answers it;
    /// `Lost` or [`GpuFailure::Refused`] from the records' write, with no image taken;
    /// [`GpuFailure::NoImage`] when the surface gave none with nothing seen; `Refused` for a
    /// draw wgpu refused, its image discarded; `Lost` for a loss seen at Direct3D's present,
    /// the image consumed, and `Poisoned` for anything else caught there. `Ok` means Direct3D
    /// took the image.
    pub fn present(
        &mut self,
        surface: &Surface,
        frame: &FrameBuf,
        built: &[&Built],
        view: View,
    ) -> Result<Drawn, GpuFailure> {
        self.present_with(surface, frame, built, view, |_| {})
    }

    /// [`Gpu::present`], with `hook` run inside the draw's scopes once an image is taken.
    pub(crate) fn present_with(
        &mut self,
        surface: &Surface,
        frame: &FrameBuf,
        built: &[&Built],
        view: View,
        hook: impl FnOnce(&wgpu::Device),
    ) -> Result<Drawn, GpuFailure> {
        self.usable()?;
        let raw = match &surface.raw {
            Some(raw) if surface.gpu == self.id => raw,
            _ => return Err(GpuFailure::Mismatch),
        };
        let pictures = self.pictures(frame, None, built)?;
        let (first, records) = frame.span(pictures);
        self.stage_records(first, records, view, surface.size)?;
        self.live()?;
        let mut image = Image {
            surface,
            texture: None,
            armed: true,
        };
        // shortcut: wgpu may wait 1 s here with no status; the owner's present deadline covers it.
        let took = scoped(&self.device, || image.take(raw.get_current_texture()));
        let seen = self.seen(&took);
        if image.texture.is_none() {
            let answer = without_image(seen);
            if answer == GpuFailure::NoImage {
                image.disarm();
            }
            return Err(answer);
        }
        if seen != Seen::NOTHING {
            return Err(GpuFailure::Poisoned);
        }
        let done = self.submitted + 1;
        let prepared = scoped(&self.device, || {
            hook(&self.device);
            let texture = &image.texture.as_ref()?.texture;
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let (encoder, drawn) =
                self.encode(&surface.samples, &view, frame, pictures, built, done);
            Some((encoder.finish(), drawn))
        });
        let seen = self.seen(&prepared);
        if seen.lost || seen.invalid {
            return Err(GpuFailure::Poisoned);
        }
        let Ok(Some((commands, drawn))) = prepared else {
            image.discard();
            return Err(GpuFailure::Refused);
        };
        if self.submit_with(|| Some(commands)).is_err() {
            return Err(GpuFailure::Poisoned);
        }
        let presented = scoped(&self.device, move || image.present());
        self.live()?;
        if presented.is_err() {
            // No test reaches this while the Gpu and its Surface own the surface, image and queue:
            // a failing Direct3D 12 Present loses the device; core refused first, image unconsumed.
            surface.poison();
            return Err(GpuFailure::Poisoned);
        }
        Ok(drawn)
    }

    /// Drops `surface` once the device's rest is proved and every submission it counted has
    /// retired, reading the watch and polling without blocking up to 2,000 times a millisecond
    /// apart, about 2 s. A device still there owes the proof too: a removal just after a check
    /// that found it there would meet whatever its queue hadn't finished. A device lost at rest,
    /// latched or as Direct3D reports it, is polled the same way, and its count retires at the
    /// first poll. Otherwise, once poisoned, with the device lost and its rest not proved, or
    /// with the polls run out, it forgets the surface, keeps its charge and poisons.
    ///
    /// # Errors
    /// Hands `surface` back untouched when another device made it.
    #[expect(
        clippy::result_large_err,
        reason = "a refused surface goes back to its caller whole, on a path that never repeats"
    )]
    pub fn release_surface(&mut self, surface: Surface) -> Result<Released, Surface> {
        self.release_polling(surface, POLLS)
    }

    /// [`Gpu::release_surface`] with `polls` polls at most.
    #[expect(
        clippy::result_large_err,
        reason = "a refused surface goes back to its caller whole, on a path that never repeats"
    )]
    pub(crate) fn release_polling(
        &mut self,
        mut surface: Surface,
        polls: u32,
    ) -> Result<Released, Surface> {
        if surface.gpu != self.id {
            return Err(surface);
        }
        self.surfaces = self.surfaces.saturating_sub(1);
        for _ in 0..polls {
            // The read that proves rest, or finds the device gone before it could.
            let lost = self.observe().is_err() || self.gone();
            if poisoned() || (lost && !self.rested()) {
                break;
            }
            if self.rested() {
                // A non-blocking poll can't reach wgpu's fatal handler here, on a lost device
                // either. Until rest is proved nothing is polled: the marker arrives without it.
                drop(self.device.poll(wgpu::PollType::Poll));
                if self.retired.load(Ordering::Acquire) >= self.submitted {
                    surface.raw = None;
                    self.budget.refund(surface.bytes);
                    return Ok(Released::Dropped);
                }
            }
            thread::sleep(Duration::from_millis(1));
        }
        // shortcut: a loss with work in flight keeps drawing off until restart, since no order of
        // teardown is safe under the software renderer's running frame; OSC-1344 would recover it.
        mem::forget(surface.raw.take());
        surface.poison();
        Ok(Released::Forgotten)
    }

    /// Whether the device is lost, latched or as Direct3D reports it: unconfiguring a swap chain
    /// whose device went with work in flight, or tearing that device down, can crash the process.
    pub(super) fn gone(&self) -> bool {
        self.live().is_err() || platform::removed(&self.device)
    }

    /// What the error scopes of `scoped` and both latches showed.
    fn seen<T>(&self, scoped: &Result<T, GpuFailure>) -> Seen {
        Seen {
            caught: scoped.is_err(),
            lost: self.lost.load(Ordering::Acquire),
            invalid: self.invalid.load(Ordering::Acquire),
        }
    }
}

/// What a call's error scopes and both latches showed once it returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seen {
    caught: bool,
    lost: bool,
    invalid: bool,
}

impl Seen {
    const NOTHING: Self = Self {
        caught: false,
        lost: false,
        invalid: false,
    };
}

/// The answer when the surface gave no image. Direct3D 12's acquire fails only before it counts
/// an image out, so with nothing seen nothing is held; anything seen may hide a counted image.
fn without_image(seen: Seen) -> GpuFailure {
    if seen == Seen::NOTHING {
        GpuFailure::NoImage
    } else {
        GpuFailure::Poisoned
    }
}

/// The surface's image, held from before the take to a proved disposal. Dropped armed, on an
/// early return or an unwind, it forgets the image and poisons: wgpu skips its discard in a panic.
struct Image<'a> {
    surface: &'a Surface,
    texture: Option<wgpu::SurfaceTexture>,
    armed: bool,
}

impl Image<'_> {
    /// Moves an image the surface gave straight into the slot.
    fn take(&mut self, current: wgpu::CurrentSurfaceTexture) {
        if let wgpu::CurrentSurfaceTexture::Success(texture)
        | wgpu::CurrentSurfaceTexture::Suboptimal(texture) = current
        {
            self.texture = Some(texture);
        }
    }

    /// No image was taken, with nothing seen.
    fn disarm(mut self) {
        self.armed = false;
    }

    /// Hands the image back to wgpu, which shows nothing.
    fn discard(mut self) {
        drop(self.texture.take());
        self.armed = false;
    }

    /// Presents the image. The guard stays armed while wgpu runs, since it marks the image
    /// presented before it calls core.
    fn present(mut self) {
        if let Some(texture) = self.texture.take() {
            texture.present();
        }
        self.armed = false;
    }
}

impl Drop for Image<'_> {
    fn drop(&mut self) {
        if self.armed {
            mem::forget(self.texture.take());
            self.surface.poison();
        }
    }
}

#[cfg(all(test, windows))]
impl Surface {
    /// The swap chain's count of presents and its number of buffers.
    pub(crate) fn swap_chain(&self) -> [u32; 2] {
        platform::swap_chain(self.raw.as_ref().expect("a configured surface"))
    }
}

#[cfg(all(test, windows))]
impl Gpu {
    /// Raises a validation error on `device`: a buffer whose usage is empty.
    pub(crate) fn refuse(device: &wgpu::Device) {
        drop(device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 4,
            usage: wgpu::BufferUsages::empty(),
            mapped_at_creation: false,
        }));
    }

    /// Removes `device`'s Direct3D 12 device under wgpu, for this process only.
    pub(crate) fn removing(device: &wgpu::Device) {
        platform::remove(device);
    }
}

#[cfg(test)]
mod tests {
    use super::{GpuFailure, Seen, without_image};

    #[test]
    fn no_image_is_clean_only_with_no_scope_error_and_both_latches_clear() {
        let cases = [
            (Seen::NOTHING, GpuFailure::NoImage),
            (
                Seen {
                    caught: true,
                    ..Seen::NOTHING
                },
                GpuFailure::Poisoned,
            ),
            (
                Seen {
                    lost: true,
                    ..Seen::NOTHING
                },
                GpuFailure::Poisoned,
            ),
            (
                Seen {
                    invalid: true,
                    ..Seen::NOTHING
                },
                GpuFailure::Poisoned,
            ),
        ];
        for (seen, answer) in cases {
            assert_eq!(without_image(seen), answer, "{seen:?}");
        }
    }
}
