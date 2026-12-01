//! A geometry's labels on the GPU: an atlas of the page's used part, each label's cell, anchor
//! and opacity in a buffer, and the pipeline that draws them upright on whole pixels.

use std::fmt;

use super::{FORMAT, GpuFailure, SAMPLES, bytes, stage};
use crate::stage::{Placed, extent};

/// Words per encoded label: its cell packed in two, its anchor, baseline row, opacity, whether
/// an override recolours it, and one of padding.
const LABEL_WORDS: usize = 8;

/// A geometry's labels for its upload: where each sits on the page, and the page read in place.
#[derive(Clone, Copy)]
pub struct Page<'a> {
    /// Every label placed, in primitive order.
    pub placed: &'a [Placed],
    /// The page's rows from its top, premultiplied BGRA, at least as many as the labels cover.
    pub pixels: &'a [u8],
    /// Bytes from one row of `pixels` to the next.
    pub stride: u32,
}

/// The pixels and the labels are drawing content: their counts only.
impl fmt::Debug for Page<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Page")
            .field("labels", &self.placed.len())
            .field("bytes", &self.pixels.len())
            .finish_non_exhaustive()
    }
}

impl Page<'_> {
    /// Bytes its atlas texture and its label buffer request.
    pub(super) fn bytes(&self) -> Result<u64, GpuFailure> {
        let [width, height] = extent(self.placed).map(u64::from);
        Ok(4 * width * height + bytes(self.placed.len(), LABEL_WORDS * 4)?)
    }
}

/// The label pipeline, the layout of a geometry's label bind group and the sampler every atlas
/// is read through.
pub(super) struct Labels {
    layout: wgpu::BindGroupLayout,
    pub(super) pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
}

/// The label stages of `shader` as a pipeline after the records' group, `records`.
pub(super) fn pipeline<'a>(
    device: &wgpu::Device,
    records: &wgpu::BindGroupLayout,
    shader: &wgpu::ShaderModule,
    options: impl Fn() -> wgpu::PipelineCompilationOptions<'a>,
) -> Labels {
    let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty,
        count: None,
    };
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            entry(
                0,
                wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
            ),
            entry(
                1,
                wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            ),
            entry(
                2,
                wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
            ),
        ],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(records), Some(&layout)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("label_vertex"),
            compilation_options: options(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState {
            count: SAMPLES,
            ..Default::default()
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("label_fragment"),
            compilation_options: options(),
            targets: &[Some(wgpu::ColorTargetState {
                format: FORMAT,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    });
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });
    Labels {
        layout,
        pipeline,
        sampler,
    }
}

/// Creates `page`'s atlas and label buffer, queues their writes and binds them; none when wgpu
/// refuses the buffer's write or the device is lost.
pub(super) fn upload(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    labels: &Labels,
    page: Page<'_>,
) -> Option<wgpu::BindGroup> {
    let [width, height] = extent(page.placed).map(u32::from);
    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: bytes(page.placed.len(), LABEL_WORDS * 4).ok()?,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    stage::<LABEL_WORDS>(
        queue,
        &buffer,
        page.placed.len(),
        page.placed.iter().flat_map(words),
    )?;
    // shortcut: wgpu copies these rows into an upload buffer of its own, uncounted; move to an
    // owned mapped buffer if a measurement ever shows staging pressure.
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        page.pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(page.stride),
            rows_per_image: None,
        },
        size,
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &labels.layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&labels.sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: buffer.as_entire_binding(),
            },
        ],
    }))
}

/// A label as drawing reads it: its cell's corner and size, two `u16`s a word, then its
/// anchor, baseline row, opacity and recolour flag.
fn words(placed: &Placed) -> [u32; LABEL_WORDS] {
    let [x, y, width, height] = placed.cell.map(u32::from);
    let label = &placed.label;
    [
        x | (y << 16),
        width | (height << 16),
        label.anchor[0].to_bits(),
        label.anchor[1].to_bits(),
        f32::from(label.baseline).to_bits(),
        label.color.opacity.to_bits(),
        u32::from(label.recolour),
        0,
    ]
}
