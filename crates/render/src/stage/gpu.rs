//! The GPU half of the stage side: one Direct3D 12 device, a budget of the resource bytes it
//! requests, meshes uploaded as [`Built`] geometries and [`Target`] images to draw into. Only a
//! surface waits on the GPU; elsewhere wgpu answers its native futures at once, and a charge the
//! GPU may still read is held until the submission that last reads it retires
//! (docs/development/render.md).
//!
//! Known limits: this crate's calls avoid every wgpu entry that reaches wgpu's fatal handler, and
//! the carried wgpu-core reports a device removed under a queue write as lost. Other Direct3D
//! failures still panic inside wgpu: for example, wgpu-hal unwraps the timestamp frequency while a
//! device opens, and dropping the device after a submission panics when a wait fails
//! unexpectedly, or when its last wait runs out of memory or meets a hang. A release build aborts
//! on panic, so these must be closed before a shell hosts the renderer.

mod draw;
mod label;
mod rest;
#[cfg(all(test, windows))]
mod shader;
mod surface;

use std::{
    cell::Cell,
    fmt,
    ops::Range,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context, Poll, Waker},
};

pub use draw::{Drawn, View};
pub use label::Page;
#[cfg(all(test, windows))]
pub(crate) use shader::shader_device;
pub use surface::{Released, Surface};

use super::{
    GeometryId, Mesh, Piece, Record, Vertex,
    mesh::{range, span},
    platform::Watch,
};
use crate::limits::{INPUT_OBJECTS, INPUT_PRIMS, MAX_LABELS, STAGE_RECORDS, UPLOADED};

/// The image format drawing needs, as GPUI's Windows renderer draws paths.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;
/// Samples per pixel, as GPUI's Windows renderer draws paths.
const SAMPLES: u32 = 4;
/// Released charges a budget tracks one by one; past them it merges into its newest.
const WAITING: usize = 8;

/// Why the GPU side can't do what it was asked: a fixed kind with no content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GpuFailure {
    /// No Direct3D 12 back end in this build, or no adapter of the kind asked for.
    #[error("no Direct3D 12 adapter")]
    NoAdapter,
    /// The adapter lacks what drawing needs, or wgpu didn't answer at once.
    #[error("the GPU can't open the device drawing needs")]
    NoDevice,
    /// The request passes the budget, or every geometry slot is held.
    #[error("the request passes the renderer's GPU budget")]
    Budget,
    /// An image of zero size or past the device's limit.
    #[error("an image size of zero or past the device's limit")]
    Size,
    /// The GPU refused to create or stage a resource.
    #[error("the GPU refused a resource")]
    Refused,
    /// The mesh holds no finished geometry.
    #[error("the mesh holds no finished geometry")]
    Unfinished,
    /// A resource of another device, a geometry no drawn picture shows, a picture the frame
    /// doesn't list or a record outside its geometry.
    #[error("a resource or picture that doesn't belong to the draw")]
    Mismatch,
    /// The device is lost: every later upload, target and draw answers this. Releases of geometry
    /// and targets still take back their slots; a surface's release drops it when the device was
    /// at rest, and otherwise forgets it and poisons.
    #[error("the GPU device was lost")]
    Lost,
    /// The surface gave no image, with no loss and no error seen: nothing is held.
    #[error("the surface gave no image")]
    NoImage,
    /// A failure left an image or a submission in doubt: every GPU call refuses until the app
    /// restarts.
    #[error("the GPU side is poisoned until the app restarts")]
    Poisoned,
}

/// One Direct3D 12 device and what every draw on it shares.
pub struct Gpu {
    id: u64,
    /// The device's marker fence and its wake. It drops before the device it holds.
    watch: Watch,
    /// Whether the queue is proved done with the work it was handed.
    rest: rest::Rest,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// Set once, by the loss callback, the uncaptured-error handler or an upload or draw whose
    /// write wgpu refused with no error to say why; never cleared.
    lost: Arc<AtomicBool>,
    /// Set once, by the loss callback alone, so a loss can be told from a failure.
    invalid: Arc<AtomicBool>,
    /// Surfaces configured and not yet released, whose release counts on every submission.
    surfaces: u32,
    /// The newest submission the GPU has finished, moved only by each draw's work-done callback.
    retired: Arc<AtomicU64>,
    /// Submissions made so far; the next one carries every write queued since.
    submitted: u64,
    budget: Budget,
    /// Range tables for the geometries not uploaded, reserved at open.
    tables: Vec<Tables>,
    /// Every record of a frame, encoded.
    records: wgpu::Buffer,
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
    labels: label::Labels,
    #[cfg(all(test, windows))]
    on_cpu: bool,
    #[cfg(all(test, windows))]
    refuse_second: bool,
}

impl Gpu {
    /// Opens the default Direct3D 12 adapter with `budget` bytes of resources to request, the
    /// record buffer's first.
    ///
    /// # Errors
    /// [`GpuFailure::NoAdapter`] without Direct3D 12 or an adapter; [`GpuFailure::NoDevice`]
    /// when the adapter lacks 4x multisampling and resolve of the image format, sample-rate
    /// shading or vertex-stage storage buffers, or when the device is lost, can't be watched or
    /// refuses its pipeline while opening, or once the process is poisoned;
    /// [`GpuFailure::Budget`] when the record buffer doesn't fit.
    pub fn open(budget: u64) -> Result<Self, GpuFailure> {
        Self::open_with(&wgpu::RequestAdapterOptions::default(), budget)
    }

    fn open_with(
        options: &wgpu::RequestAdapterOptions<'_, '_>,
        budget: u64,
    ) -> Result<Self, GpuFailure> {
        static DEVICES: AtomicU64 = AtomicU64::new(0);
        if surface::poisoned() {
            return Err(GpuFailure::NoDevice);
        }
        if !wgpu::Instance::enabled_backend_features().contains(wgpu::Backends::DX12) {
            return Err(GpuFailure::NoAdapter);
        }
        let mut budget = Budget::new(budget);
        let records_bytes = bytes(STAGE_RECORDS, draw::RECORD_BYTES)?;
        budget.reserve(records_bytes)?;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::DX12,
            flags: wgpu::InstanceFlags::empty(),
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = ready(instance.request_adapter(options))
            .ok_or(GpuFailure::NoDevice)?
            .map_err(|_| GpuFailure::NoAdapter)?;
        let format = adapter.get_texture_format_features(FORMAT);
        let needs =
            wgpu::DownlevelFlags::MULTISAMPLED_SHADING | wgpu::DownlevelFlags::VERTEX_STORAGE;
        let samples = wgpu::TextureFormatFeatureFlags::MULTISAMPLE_X4
            | wgpu::TextureFormatFeatureFlags::MULTISAMPLE_RESOLVE;
        if !adapter.get_downlevel_capabilities().flags.contains(needs)
            || !format.flags.contains(samples)
            || !format
                .allowed_usages
                .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
        {
            return Err(GpuFailure::NoDevice);
        }
        // wgpu's default hint reserves a 128 MiB and a 64 MiB block at the first allocation.
        // shortcut: small blocks raised a cap-sized upload's p99 about 1.7x in a loop the product
        // never runs, go back to the default if the frame loop's measurement shows it in a frame.
        let descriptor = wgpu::DeviceDescriptor {
            // Direct3D 12 makes a shader-visible heap this many descriptors deep when the device
            // opens (default: a million); the stage binds a few per uploaded geometry.
            required_limits: wgpu::Limits {
                max_non_sampler_bindings: 1_024,
                ..wgpu::Limits::default()
            },
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..wgpu::DeviceDescriptor::default()
        };
        let (device, queue) = ready(adapter.request_device(&descriptor))
            .ok_or(GpuFailure::NoDevice)?
            .map_err(|_| GpuFailure::NoDevice)?;
        let lost = Arc::new(AtomicBool::new(false));
        let invalid = Arc::new(AtomicBool::new(false));
        let (latch, gone) = (Arc::clone(&lost), Arc::clone(&invalid));
        device.set_device_lost_callback(move |_, _| {
            gone.store(true, Ordering::Release);
            latch.store(true, Ordering::Release);
        });
        let latch = Arc::clone(&lost);
        device.on_uncaptured_error(Arc::new(move |_| latch.store(true, Ordering::Release)));
        let watch = Watch::new(&device).ok_or(GpuFailure::NoDevice)?;
        let (records, layout, pipeline, labels) =
            scoped(&device, || draw::pipeline(&device, records_bytes))
                .map_err(|_| GpuFailure::NoDevice)?;
        // A pipeline that fails to link reports outside both scopes, to the handler.
        if lost.load(Ordering::Acquire) {
            return Err(GpuFailure::NoDevice);
        }
        let mut tables = Vec::with_capacity(UPLOADED);
        tables.extend((0..UPLOADED).map(|_| Tables::new()));
        Ok(Self {
            id: DEVICES.fetch_add(1, Ordering::Relaxed),
            #[cfg(all(test, windows))]
            on_cpu: adapter.get_info().device_type == wgpu::DeviceType::Cpu,
            #[cfg(all(test, windows))]
            refuse_second: false,
            watch,
            rest: rest::Rest::Proved,
            instance,
            adapter,
            device,
            queue,
            lost,
            invalid,
            surfaces: 0,
            retired: Arc::new(AtomicU64::new(0)),
            submitted: 0,
            budget,
            tables,
            records,
            layout,
            pipeline,
            labels,
        })
    }

    /// An image of `width` by `height` pixels to draw into, charged its multisampled and its
    /// resolved texture.
    ///
    /// # Errors
    /// [`GpuFailure::Size`] for a zero side or one past the device's limit,
    /// [`GpuFailure::Budget`] past the budget, [`GpuFailure::Refused`] when the GPU refuses
    /// either texture, and [`GpuFailure::Lost`]; nothing is charged then. A reservation that
    /// waits for a release can answer `Budget` and a later one succeed, as [`Gpu::upload`]'s does.
    pub fn target(&mut self, width: u32, height: u32) -> Result<Target, GpuFailure> {
        self.usable()?;
        let most = self.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > most || height > most {
            return Err(GpuFailure::Size);
        }
        let bytes = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|pixels| pixels.checked_mul(4 * u64::from(SAMPLES + 1)))
            .ok_or(GpuFailure::Budget)?;
        self.reserve(bytes)?;
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let image = |sample_count, usage| {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size,
                mip_level_count: 1,
                sample_count,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            (texture, view)
        };
        let resolved = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
        #[cfg(all(test, windows))]
        let resolved = if self.refuse_second {
            wgpu::TextureUsages::empty()
        } else {
            resolved
        };
        let made = scoped(&self.device, || {
            [
                image(SAMPLES, wgpu::TextureUsages::RENDER_ATTACHMENT),
                image(1, resolved),
            ]
        });
        let [(_, samples), (image, view)] = self
            .live()
            .and(made)
            .inspect_err(|_| self.budget.refund(bytes))?;
        Ok(Target {
            device: self.id,
            samples,
            image,
            view,
            held: Held::new(bytes, 0),
        })
    }

    /// Uploads the geometry `mesh` last finished, with its own copy of the mesh's range tables,
    /// so the mesh can build the next geometry while this one stays, and its labels: an atlas of
    /// the part of `labels`' page they cover and their cells, read in place.
    ///
    /// # Errors
    /// [`GpuFailure::Unfinished`] for a mesh with no finished geometry; [`GpuFailure::Budget`]
    /// past the budget or with every geometry slot held; [`GpuFailure::Refused`] when the GPU
    /// refuses a buffer or a write; [`GpuFailure::Lost`]. The slot comes back at once then, and
    /// the charge too unless a write was already queued, when it waits like a released one.
    ///
    /// The bytes are staged in memory wgpu allocates for the copy, outside the budget, and
    /// reach the GPU with the device's next submission. A reservation short of bytes a release
    /// still holds submits once and polls without waiting, so it can answer `Budget` and a
    /// later one succeed.
    #[expect(
        clippy::too_many_lines,
        reason = "one charge, one error scope and one answer, which split only by passing them on"
    )]
    pub fn upload(&mut self, mesh: &Mesh, labels: Option<Page<'_>>) -> Result<Built, GpuFailure> {
        self.usable()?;
        let geometry = mesh.geometry().ok_or(GpuFailure::Unfinished)?;
        let labels = labels.filter(|page| !page.placed.is_empty());
        let sizes = [
            bytes(mesh.vertices().len(), VERTEX_WORDS * 4)?,
            bytes(mesh.indices().len(), 4)?,
            bytes(mesh.pieces().len(), PIECE_WORDS * 4)?,
        ];
        let atlas = labels.map(|page| page.bytes()).transpose()?.unwrap_or(0);
        let total = sizes
            .iter()
            .try_fold(atlas, |sum, size| sum.checked_add(*size))
            .ok_or(GpuFailure::Budget)?;
        let mut tables = self.tables.pop().ok_or(GpuFailure::Budget)?;
        if let Err(failure) = self.reserve(total) {
            self.tables.push(tables);
            return Err(failure);
        }
        let carried = self.submitted + 1;
        let buffer = |size, usage| {
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let copy = wgpu::BufferUsages::COPY_DST;
        #[cfg(all(test, windows))]
        let second = if self.refuse_second {
            wgpu::BufferUsages::empty()
        } else {
            copy
        };
        #[cfg(not(all(test, windows)))]
        let second = copy;
        let mut queued = false;
        let made = scoped(&self.device, || {
            let made = [
                buffer(sizes[0], wgpu::BufferUsages::VERTEX | copy),
                buffer(sizes[1], wgpu::BufferUsages::INDEX | second),
                buffer(sizes[2], wgpu::BufferUsages::STORAGE | copy),
            ];
            let [vertices, indices, pieces] = &made;
            let bind = draw::bind(&self.device, &self.layout, &self.records, pieces);
            let staged = stage::<VERTEX_WORDS>(
                &self.queue,
                vertices,
                mesh.vertices().len(),
                mesh.vertices().iter().flat_map(vertex_words),
            )
            .and_then(|()| {
                queued = true;
                stage::<1>(
                    &self.queue,
                    indices,
                    mesh.indices().len(),
                    mesh.indices().iter().copied(),
                )
            })
            .and_then(|()| {
                stage::<PIECE_WORDS>(
                    &self.queue,
                    pieces,
                    mesh.pieces().len(),
                    mesh.pieces().iter().flat_map(piece_words),
                )
            })
            .and_then(|()| match labels {
                Some(page) => {
                    label::upload(&self.device, &self.queue, &self.labels, page).map(Some)
                }
                None => Some(None),
            });
            (made, bind, staged)
        });
        let failure = match made {
            Ok(([vertices, indices, _], bind, Some(atlas))) => match self.live() {
                Ok(()) => {
                    let [starts, objects] = mesh.tables();
                    tables.starts.extend_from_slice(starts);
                    tables.objects.extend_from_slice(objects);
                    let placed = labels.map_or(&[][..], |page| page.placed);
                    tables.prims.extend(placed.iter().map(|label| label.prim));
                    return Ok(Built {
                        device: self.id,
                        geometry,
                        vertices,
                        indices,
                        bind,
                        atlas,
                        tables,
                        held: Held::new(total, carried),
                    });
                }
                Err(lost) => lost,
            },
            Ok((_, _, None)) => {
                // wgpu drops a lost device's errors, so a write refused with both scopes clean
                // has no other explanation.
                self.lost.store(true, Ordering::Release);
                GpuFailure::Lost
            }
            Err(failure) => self.live().err().unwrap_or(failure),
        };
        self.tables.push(tables);
        if queued {
            self.release(total, carried);
        } else {
            self.budget.refund(total);
        }
        Err(failure)
    }

    /// Gives back `built`'s geometry slot at once, and its charge once the last submission that
    /// reads it has retired, or the one that carries its writes when no draw read it: wgpu holds
    /// its buffers until then.
    ///
    /// # Errors
    /// Hands `built` back, unreleased, when another device uploaded it.
    #[expect(
        clippy::result_large_err,
        reason = "a refused geometry goes back to its caller whole, on a path that never repeats"
    )]
    pub fn release_built(&mut self, built: Built) -> Result<(), Built> {
        if built.device != self.id {
            return Err(built);
        }
        let mut tables = built.tables;
        tables.starts.clear();
        tables.objects.clear();
        tables.prims.clear();
        self.tables.push(tables);
        self.release(built.held.bytes, built.held.last.get());
        Ok(())
    }

    /// Gives back `target`'s charge once the last submission that draws into it has retired, or
    /// at once when none did: wgpu holds its textures until then.
    ///
    /// # Errors
    /// Hands `target` back, unreleased, when another device made it.
    #[expect(
        clippy::result_large_err,
        reason = "a refused target goes back to its caller whole, on a path that never repeats"
    )]
    pub fn release_target(&mut self, target: Target) -> Result<(), Target> {
        if target.device != self.id {
            return Err(target);
        }
        self.release(target.held.bytes, target.held.last.get());
        Ok(())
    }

    /// Refunds `bytes` once submission `last` has retired.
    fn release(&mut self, bytes: u64, last: u64) {
        self.budget
            .release(bytes, last, self.retired.load(Ordering::Acquire));
    }

    /// Charges `bytes`, first taking back what retired submissions released. Short, it submits
    /// the queued writes once when a waiting charge needs a submission not yet made, then checks
    /// once more after one non-blocking poll, which runs the callbacks of finished work. Nothing
    /// waits: this can answer `Budget` and a later call succeed.
    fn reserve(&mut self, bytes: u64) -> Result<(), GpuFailure> {
        self.budget.reclaim(self.retired.load(Ordering::Acquire));
        if self.budget.reserve(bytes).is_ok() {
            return Ok(());
        }
        if self.budget.waits_past(self.submitted) {
            self.submit(None)?;
        }
        // The one call here wired to wgpu's fatal handler. A non-blocking poll can't reach it on
        // Direct3D 12, whose only poll error is a fence read that never fails there; recheck this
        // if another back end is ever enabled.
        let polled = self.device.poll(wgpu::PollType::Poll).is_ok();
        // The poll runs the loss callback in the same pass as stale work-done callbacks.
        self.live()?;
        if polled {
            self.budget.reclaim(self.retired.load(Ordering::Acquire));
        }
        self.budget.reserve(bytes)
    }

    /// Submits `commands`, or only the queued writes, in error scopes. Only a submission that
    /// both scopes and the loss flag pass is counted and gets the callback that retires it.
    fn submit(&mut self, commands: Option<wgpu::CommandEncoder>) -> Result<(), GpuFailure> {
        self.submit_with(|| commands.map(wgpu::CommandEncoder::finish))
    }

    /// [`Gpu::submit`] for commands `finish` makes inside the submission's scopes. While a
    /// surface is configured an attempt that isn't counted poisons, an unwind included.
    fn submit_with(
        &mut self,
        finish: impl FnOnce() -> Option<wgpu::CommandBuffer>,
    ) -> Result<(), GpuFailure> {
        self.usable()?;
        self.hand();
        let mut uncounted =
            Uncounted((self.surfaces > 0).then(|| (self.device.clone(), self.queue.clone())));
        let submitted = scoped(&self.device, || {
            self.queue.submit(finish());
        });
        let counted = submitted
            .map_err(|failure| self.live().err().unwrap_or(failure))
            .and_then(|()| self.live());
        if let Err(failure) = counted {
            return Err(if uncounted.0.is_some() {
                GpuFailure::Poisoned
            } else {
                failure
            });
        }
        self.submitted += 1;
        let (retired, done) = (Arc::clone(&self.retired), self.submitted);
        self.queue.on_submitted_work_done(move || {
            retired.fetch_max(done, Ordering::AcqRel);
        });
        uncounted.0 = None;
        Ok(())
    }

    /// Refuses once the process is poisoned, then as [`Gpu::live`] does.
    fn usable(&self) -> Result<(), GpuFailure> {
        if surface::poisoned() {
            return Err(GpuFailure::Poisoned);
        }
        self.live()
    }

    fn live(&self) -> Result<(), GpuFailure> {
        if self.lost.load(Ordering::Acquire) {
            return Err(GpuFailure::Lost);
        }
        Ok(())
    }
}

impl Gpu {
    /// Submissions counted and not yet retired.
    pub(crate) fn in_flight(&self) -> u64 {
        self.submitted
            .saturating_sub(self.retired.load(Ordering::Acquire))
    }

    /// One non-blocking poll, which retires finished work, then the loss check.
    ///
    /// # Errors
    /// [`GpuFailure::Poisoned`] once poisoned; [`GpuFailure::Lost`] when the device is lost, or
    /// for a poll that fails, which Direct3D 12's can't.
    pub(crate) fn poll(&mut self) -> Result<(), GpuFailure> {
        self.usable()?;
        let polled = self.device.poll(wgpu::PollType::Poll);
        self.live()?;
        polled.map(drop).map_err(|_| GpuFailure::Lost)
    }
}

/// A submission attempted while a surface is configured and not yet counted. Dropped armed, on
/// a refusal or an unwind out of `Queue::submit`, it poisons: a surface's release trusts the
/// count.
struct Uncounted(Option<(wgpu::Device, wgpu::Queue)>);

impl Drop for Uncounted {
    fn drop(&mut self) {
        if let Some((device, queue)) = &self.0 {
            surface::poison(device, queue);
        }
    }
}

/// Counts only: nothing here is the drawing's.
impl fmt::Debug for Gpu {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gpu")
            .field("submitted", &self.submitted)
            .field("surfaces", &self.surfaces)
            .field("budget", &self.budget)
            .field("free_tables", &self.tables.len())
            .finish_non_exhaustive()
    }
}

/// An image to draw into: a 4x multisampled texture resolved into a single-sampled one. It is
/// provisional, as a [`Built`] is: its textures were created with no error and no loss seen,
/// not confirmed on the GPU, and a draw of a frame with no records stages no write that could
/// notice a loss. Hand it back with [`Gpu::release_target`]: one dropped instead keeps its
/// charge for the device's life.
pub struct Target {
    device: u64,
    samples: wgpu::TextureView,
    image: wgpu::Texture,
    view: wgpu::TextureView,
    held: Held,
}

impl Target {
    /// Width and height in pixels.
    pub fn size(&self) -> [u32; 2] {
        let size = self.image.size();
        [size.width, size.height]
    }
}

/// Its size only.
impl fmt::Debug for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Target")
            .field("size", &self.size())
            .finish_non_exhaustive()
    }
}

/// One geometry on the GPU, with the range tables that resolve its records. It is provisional:
/// its buffers were created and its writes handed to wgpu with no error and no loss seen, not
/// confirmed on the GPU. wgpu reports nothing when a device is lost under a write, so such a
/// loss shows only once it is latched, when every later upload answers `Lost`, and nothing of
/// this geometry is drawn. Hand it back with [`Gpu::release_built`]: one dropped instead keeps
/// its charge and its table slot for the device's life.
pub struct Built {
    device: u64,
    geometry: GeometryId,
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    /// Its records and its pieces, which it keeps alive.
    bind: wgpu::BindGroup,
    /// Its atlas, label buffer and the sampler, which it keeps alive; none without labels.
    atlas: Option<wgpu::BindGroup>,
    tables: Tables,
    held: Held,
}

impl Built {
    /// Bytes one geometry slot's range tables reserve.
    pub const TABLE_BYTES: usize =
        size_of::<Tables>() + (INPUT_PRIMS + 1 + INPUT_OBJECTS + MAX_LABELS) * size_of::<u32>();

    /// The geometry it holds.
    pub fn geometry(&self) -> GeometryId {
        self.geometry
    }

    /// The indices a record draws from this geometry, if it names primitives of one of its
    /// objects: [`Mesh::range`] as it was when this geometry was uploaded.
    pub fn range(&self, record: &Record) -> Option<Range<u32>> {
        range(&self.tables.starts, &self.tables.objects, record)
    }

    /// Its labels' bind group and the vertices that draw the labels of the primitives `record`
    /// names, six a label; none without any.
    fn labels(&self, record: &Record) -> Option<(&wgpu::BindGroup, Range<u32>)> {
        let atlas = self.atlas.as_ref()?;
        let span = span(&self.tables.starts, &self.tables.objects, record)?;
        let [first, end] = [span.start, span.end]
            .map(|prim| u32::try_from(self.tables.prims.partition_point(|at| *at < prim) * 6));
        let vertices = first.ok()?..end.ok()?;
        (!vertices.is_empty()).then_some((atlas, vertices))
    }

    /// The bytes one slot's range tables really reserve.
    #[cfg(test)]
    pub(crate) fn reserved_tables() -> usize {
        let tables = Tables::new();
        size_of::<Tables>()
            + (tables.starts.capacity() + tables.objects.capacity() + tables.prims.capacity())
                * size_of::<u32>()
    }
}

/// Which geometry and its byte charge: nothing of the drawing.
impl fmt::Debug for Built {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Built")
            .field("geometry", &self.geometry)
            .field("bytes", &self.held.bytes)
            .finish_non_exhaustive()
    }
}

/// A geometry's range tables, as its mesh's: each primitive's first index then the end, and
/// each object's first primitive; and each label's primitive, in order.
struct Tables {
    starts: Vec<u32>,
    objects: Vec<u32>,
    prims: Vec<u32>,
}

impl Tables {
    fn new() -> Self {
        Self {
            starts: Vec::with_capacity(INPUT_PRIMS + 1),
            objects: Vec::with_capacity(INPUT_OBJECTS),
            prims: Vec::with_capacity(MAX_LABELS),
        }
    }
}

/// A resource's charge and the last submission that reads it: the one that carries its writes
/// until a draw reads it, and 0 for none.
struct Held {
    bytes: u64,
    last: Cell<u64>,
}

impl Held {
    fn new(bytes: u64, last: u64) -> Self {
        Self {
            bytes,
            last: Cell::new(last),
        }
    }
}

/// A budget of requested resource bytes: what this device's resources asked wgpu for, not
/// measured video memory. A released charge waits for the submission that last needed it.
#[derive(Debug)]
struct Budget {
    limit: u64,
    charged: u64,
    /// `(submission, bytes)` released but maybe still held by wgpu.
    waiting: [(u64, u64); WAITING],
    len: usize,
}

impl Budget {
    fn new(limit: u64) -> Self {
        Self {
            limit,
            charged: 0,
            waiting: [(0, 0); WAITING],
            len: 0,
        }
    }

    fn reserve(&mut self, bytes: u64) -> Result<(), GpuFailure> {
        self.charged = self
            .charged
            .checked_add(bytes)
            .filter(|total| *total <= self.limit)
            .ok_or(GpuFailure::Budget)?;
        Ok(())
    }

    fn refund(&mut self, bytes: u64) {
        self.charged = self.charged.saturating_sub(bytes);
    }

    /// Refunds `bytes` at once when submission `last` has retired; otherwise waits for it,
    /// merged into the newest wait when every one is taken, which only holds the merged charge
    /// longer.
    fn release(&mut self, bytes: u64, last: u64, retired: u64) {
        if last <= retired {
            return self.refund(bytes);
        }
        if self.len == WAITING {
            let newest = &mut self.waiting[WAITING - 1];
            *newest = (newest.0.max(last), newest.1 + bytes);
            return;
        }
        self.waiting[self.len] = (last, bytes);
        self.len += 1;
    }

    /// Whether a waiting charge needs a submission after `submitted`.
    fn waits_past(&self, submitted: u64) -> bool {
        self.waiting[..self.len]
            .iter()
            .any(|(last, _)| *last > submitted)
    }

    fn reclaim(&mut self, retired: u64) {
        let mut kept = 0;
        for at in 0..self.len {
            let (last, bytes) = self.waiting[at];
            if last <= retired {
                self.refund(bytes);
            } else {
                self.waiting[kept] = (last, bytes);
                kept += 1;
            }
        }
        self.len = kept;
    }
}

/// Words per encoded vertex: position, along, skip, reveal, weight and piece.
const VERTEX_WORDS: usize = 7;
/// Words per encoded piece: colour, opacity, length, flags and two of padding.
const PIECE_WORDS: usize = 8;
/// Piece flags, as drawing reads them.
const DASHED: u32 = 1;
const REVEALED: u32 = 2;
const RETRACE: u32 = 4;

/// A vertex as drawing reads it, field by field.
fn vertex_words(vertex: &Vertex) -> [u32; VERTEX_WORDS] {
    let [x, y] = vertex.at;
    let [x, y, along, skip, reveal, weight] = [
        x,
        y,
        vertex.along,
        vertex.skip,
        vertex.reveal,
        vertex.weight,
    ]
    .map(f32::to_bits);
    [x, y, along, skip, reveal, weight, vertex.piece]
}

/// A piece as drawing reads it: its paint's channels from 0 to 1, opacity, length, flags.
fn piece_words(piece: &Piece) -> [u32; PIECE_WORDS] {
    let [red, green, blue] = channels(piece.color.rgb).map(f32::to_bits);
    let flags = [
        (piece.dashed, DASHED),
        (piece.revealed, REVEALED),
        (piece.retrace, RETRACE),
    ]
    .into_iter()
    .filter_map(|(set, flag)| set.then_some(flag))
    .sum();
    [
        red,
        green,
        blue,
        piece.color.opacity.to_bits(),
        piece.length.to_bits(),
        flags,
        0,
        0,
    ]
}

/// Packed `0xRRGGBB` as red, green and blue from 0 to 1.
fn channels(rgb: u32) -> [f32; 3] {
    let [_, red, green, blue] = rgb.to_be_bytes();
    [red, green, blue].map(|channel| f32::from(channel) / 255.0)
}

/// Bytes a buffer of `len` items of `each` bytes requests: at least one item, so no buffer
/// or binding is empty.
fn bytes(len: usize, each: usize) -> Result<u64, GpuFailure> {
    len.max(1)
        .checked_mul(each)
        .and_then(|bytes| u64::try_from(bytes).ok())
        .ok_or(GpuFailure::Budget)
}

/// Stages `words` for the start of `buffer` and zeros for the rest. Dropping the view queues
/// the copy; none answers when wgpu refuses the write or the device is lost.
fn stage<const N: usize>(
    queue: &wgpu::Queue,
    buffer: &wgpu::Buffer,
    items: usize,
    words: impl Iterator<Item = u32>,
) -> Option<()> {
    let mut view = queue.write_buffer_with(buffer, 0, wgpu::BufferSize::new(buffer.size())?)?;
    let (head, mut rest) = view.slice(..).split_at(items * N * 4);
    head.into_chunks::<4>()
        .0
        .write_iter(words.map(u32::to_le_bytes));
    rest.fill(0);
    Some(())
}

/// Runs `create` in error scopes for validation and memory.
///
/// # Errors
/// [`GpuFailure::Refused`] when either caught an error, [`GpuFailure::NoDevice`] when wgpu
/// didn't answer at once.
fn scoped<T>(device: &wgpu::Device, create: impl FnOnce() -> T) -> Result<T, GpuFailure> {
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let valid = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let made = create();
    match (ready(valid.pop()), ready(memory.pop())) {
        (Some(None), Some(None)) => Ok(made),
        (Some(_), Some(_)) => Err(GpuFailure::Refused),
        _ => Err(GpuFailure::NoDevice),
    }
}

/// A native wgpu future's answer: they are ready when made, so one poll reads it. A future
/// still pending answers none, and the caller fails closed rather than spin.
fn ready<T>(future: impl Future<Output = T>) -> Option<T> {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(answer) => Some(answer),
        Poll::Pending => None,
    }
}

#[cfg(all(test, windows))]
impl Gpu {
    /// Opens Direct3D 12's software adapter, as every device test does.
    pub(crate) fn software(budget: u64) -> Result<Self, GpuFailure> {
        let options = wgpu::RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        };
        Self::open_with(&options, budget)
    }

    pub(crate) fn on_cpu(&self) -> bool {
        self.on_cpu
    }

    pub(crate) fn charged(&self) -> u64 {
        self.budget.charged
    }

    pub(crate) fn free_tables(&self) -> usize {
        self.tables.len()
    }

    /// Makes every later upload's second buffer refuse its write, and every later target's
    /// second texture invalid.
    pub(crate) fn refuse_second(&mut self) {
        self.refuse_second = true;
    }

    /// Whether the loss flag is set, without polling.
    pub(crate) fn flagged(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    /// Whether wgpu's own loss callback has run.
    pub(crate) fn invalid(&self) -> bool {
        self.invalid.load(Ordering::Acquire)
    }

    pub(crate) fn submitted(&self) -> u64 {
        self.submitted
    }

    /// Counts one submission more than was made, so its retirement never comes.
    pub(crate) fn count_unretired(&mut self) {
        self.submitted += 1;
    }

    pub(crate) fn max_side(&self) -> u32 {
        self.device.limits().max_texture_dimension_2d
    }

    pub(crate) fn poisoned() -> bool {
        surface::poisoned()
    }

    /// The instance, whose report still counts what a poison pinned once the `Gpu` is gone.
    pub(crate) fn instance(&self) -> wgpu::Instance {
        self.instance.clone()
    }

    /// Removes the Direct3D 12 device under wgpu, for this process only.
    pub(crate) fn remove(&self) {
        Self::removing(&self.device);
    }

    /// Holds the queue, ahead of what it is handed from now on, until the gate is opened.
    pub(crate) fn hold(&self) -> crate::stage::platform::Gate {
        self.watch.hold(&self.device)
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the loss tests need a device that wgpu itself reports lost"
    )]
    pub(crate) fn destroy(&self) {
        self.device.destroy();
    }

    /// One non-blocking poll; whether the device is lost afterwards.
    pub(crate) fn step(&self) -> bool {
        drop(self.device.poll(wgpu::PollType::Poll));
        self.lost.load(Ordering::Acquire)
    }

    /// Waits up to ten seconds for every submission, running its work-done callback. Test only:
    /// a waiting poll panics on a device error.
    pub(crate) fn settle(&self) {
        let wait = wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(std::time::Duration::from_secs(10)),
        };
        self.device.poll(wait).expect("the submitted work finishes");
    }

    /// The resolved image's pixels, row by row, each as its four bytes `[B, G, R, A]`. Test only:
    /// it maps a buffer and waits for it, which panics on a lost device.
    pub(crate) fn read(&self, target: &Target) -> Vec<[u8; 4]> {
        let [width, height] = target.size();
        let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(row * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            target.image.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: None,
                },
            },
            target.image.size(),
        );
        self.queue.submit([encoder.finish()]);
        buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        self.settle();
        let mapped = buffer.slice(..).get_mapped_range();
        let pixels = (0..height)
            .flat_map(|y| (0..width).map(move |x| y * row + x * 4))
            .map(|at| usize::try_from(at).expect("a mapped byte index"))
            .map(|at| [mapped[at], mapped[at + 1], mapped[at + 2], mapped[at + 3]])
            .collect();
        drop(mapped);
        buffer.unmap();
        pixels
    }
}

#[cfg(all(test, windows))]
impl Target {
    /// Destroys the resolved texture, so a draw into it is refused at submission.
    pub(crate) fn destroy_image(&self) {
        self.image.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::{Budget, GpuFailure, WAITING};

    #[test]
    fn a_charge_fits_to_the_byte_and_refuses_one_past_or_an_overflow() {
        let mut budget = Budget::new(1_000);
        budget.reserve(400).expect("it fits");
        assert_eq!(
            budget.reserve(601),
            Err(GpuFailure::Budget),
            "one byte past"
        );
        assert_eq!(budget.charged, 400, "a refusal charges nothing");
        budget.reserve(600).expect("exactly the rest fits");
        let mut full = Budget::new(u64::MAX);
        full.reserve(u64::MAX - 1).expect("it fits");
        assert_eq!(
            full.reserve(2),
            Err(GpuFailure::Budget),
            "the sum overflows"
        );
        assert_eq!(full.charged, u64::MAX - 1);
    }

    #[test]
    fn a_released_charge_waits_for_its_last_submission_and_never_unbounded() {
        let mut budget = Budget::new(10_000);
        budget.reserve(3_000).expect("it fits");
        budget.release(100, 0, 0);
        assert_eq!(budget.charged, 2_900, "never submitted: refunded at once");
        budget.release(200, 5, 4);
        assert_eq!(budget.charged, 2_900, "submission 5 still runs");
        budget.reclaim(4);
        assert_eq!(budget.charged, 2_900);
        budget.reclaim(5);
        assert_eq!(budget.charged, 2_700, "refunded once 5 retires");
        for last in 1..=10 {
            budget.release(10, 20 + last, 0);
        }
        assert_eq!(
            budget.len, WAITING,
            "past its slots a wait merges into the newest"
        );
        budget.reclaim(28);
        assert_eq!(
            budget.charged, 2_630,
            "the seven waits for 21 to 27 are refunded"
        );
        budget.reclaim(30);
        assert_eq!(
            budget.charged, 2_600,
            "the merged wait holds until the newest retires"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn without_direct3d_12_in_the_build_there_is_no_adapter() {
        assert_eq!(
            super::Gpu::open(u64::MAX).err(),
            Some(GpuFailure::NoAdapter)
        );
    }
}
