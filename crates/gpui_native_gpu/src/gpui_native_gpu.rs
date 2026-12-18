//! A thin GPU layer on the native renderer of a GPUI window: Metal on macOS and iOS,
//! Direct3D 11 on Windows. Applications render and compute into [`Texture`]s on the
//! window's queue during paint and show them with `Window::paint_shader`.

#[cfg(feature = "build")]
pub mod build;
mod read;
#[cfg_attr(not(any(target_os = "macos", target_os = "ios")), allow(dead_code))]
mod shader;
mod types;
mod viewport;

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[path = "metal.rs"]
mod backend;
#[cfg(target_os = "windows")]
#[path = "d3d11.rs"]
mod backend;
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "windows")))]
#[path = "stub.rs"]
mod backend;

pub use read::ReadFuture;
pub use shader::ShaderSource;
pub use types::*;
pub use viewport::{ViewportAttachments, ViewportTarget, ViewportTargetDesc};

use std::{ops::Range, rc::Rc};

/// A GPU device shared with GPUI's renderer. Not `Send`: use it on the thread that paints.
pub struct GpuDevice(backend::Device, Rc<viewport::SharedCache>);

impl GpuDevice {
    /// The device `window` renders with.
    #[cfg(feature = "gpui")]
    pub fn for_window(window: &gpui::Window) -> Result<Self, GpuError> {
        backend::Device::for_window(window).map(Self::wrap)
    }

    /// Wraps a Metal device. `queue` serves reads and frames not tied to a window.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub fn from_raw(
        device: objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_metal::MTLDevice>>,
        queue: objc2::rc::Retained<
            objc2::runtime::ProtocolObject<dyn objc2_metal::MTLCommandQueue>,
        >,
    ) -> Result<Self, GpuError> {
        backend::Device::from_raw(device, queue).map(Self::wrap)
    }

    /// Wraps a Direct3D 11 device.
    #[cfg(target_os = "windows")]
    pub fn from_raw(
        device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    ) -> Result<Self, GpuError> {
        backend::Device::from_raw(device).map(Self::wrap)
    }

    fn wrap(device: backend::Device) -> Self {
        Self(device, Rc::default())
    }

    pub(crate) fn share(&self) -> Self {
        Self(self.0.clone(), self.1.clone())
    }

    pub(crate) fn shared_attachments(&self) -> &viewport::SharedCache {
        &self.1
    }

    /// Size and alignment limits.
    pub fn limits(&self) -> Limits {
        self.0.limits()
    }

    /// Optional features.
    pub fn capabilities(&self) -> Capabilities {
        self.0.capabilities()
    }

    /// Creates a texture. Its contents are undefined until written or rendered.
    pub fn create_texture(&self, desc: &TextureDesc<'_>) -> Result<Texture, GpuError> {
        desc.validate(&self.limits(), &self.capabilities())?;
        self.0.create_texture(desc).map(Texture)
    }

    /// Creates a buffer filled with zeros, or with `contents` when given.
    pub fn create_buffer(
        &self,
        desc: &BufferDesc<'_>,
        contents: Option<&[u8]>,
    ) -> Result<Buffer, GpuError> {
        if desc.size == 0 {
            return Err(GpuError::InvalidArgument("buffers can't be empty".into()));
        }
        if let Some(contents) = contents
            && contents.len() as u64 > desc.size
        {
            return Err(GpuError::InvalidArgument(format!(
                "{} bytes of contents for a {}-byte buffer",
                contents.len(),
                desc.size
            )));
        }
        self.0.create_buffer(desc, contents).map(Buffer)
    }

    /// Creates a sampler.
    pub fn create_sampler(&self, desc: &SamplerDesc) -> Result<Sampler, GpuError> {
        self.0.create_sampler(desc).map(Sampler)
    }

    /// Loads a shader's precompiled binary, or compiles it with the `runtime_shaders` feature.
    pub fn create_shader(&self, source: &ShaderSource) -> Result<Shader, GpuError> {
        self.0.create_shader(source).map(Shader)
    }

    /// Creates a render pipeline.
    pub fn create_render_pipeline(
        &self,
        desc: &RenderPipelineDesc<'_>,
    ) -> Result<RenderPipeline, GpuError> {
        if desc.vertex_buffers.len() > shader::MAX_VERTEX_BUFFERS as usize {
            return Err(GpuError::InvalidArgument(format!(
                "at most {} vertex buffers",
                shader::MAX_VERTEX_BUFFERS
            )));
        }
        if desc.color_targets.len() > self.limits().max_color_attachments as usize {
            return Err(GpuError::InvalidArgument("too many color targets".into()));
        }
        self.0.create_render_pipeline(desc).map(RenderPipeline)
    }

    /// Creates a compute pipeline. Needs [`Capabilities::compute`].
    pub fn create_compute_pipeline(
        &self,
        desc: &ComputePipelineDesc<'_>,
    ) -> Result<ComputePipeline, GpuError> {
        if !self.capabilities().compute {
            return Err(GpuError::Unsupported("compute"));
        }
        self.0.create_compute_pipeline(desc).map(ComputePipeline)
    }

    /// Starts recording work for `window`'s queue. Submit it during paint so the frame
    /// GPUI draws next sees the results.
    #[cfg(feature = "gpui")]
    pub fn begin_frame(&self, window: &gpui::Window) -> Result<Frame<'_>, GpuError> {
        self.begin_frame_on(&self.window_queue(window)?)
    }

    /// `window`'s queue, for starting frames on it later without the window.
    #[cfg(feature = "gpui")]
    pub fn window_queue(&self, window: &gpui::Window) -> Result<Queue, GpuError> {
        self.0.window_queue(window).map(Queue)
    }

    /// Starts recording work for `queue`.
    pub fn begin_frame_on(&self, queue: &Queue) -> Result<Frame<'_>, GpuError> {
        self.0.begin_frame_on(&queue.0).map(Frame)
    }

    /// Starts recording work for the queue given to [`Self::from_raw`], or the first window's.
    pub fn begin_frame_on_default_queue(&self) -> Result<Frame<'_>, GpuError> {
        self.0.begin_default_frame().map(Frame)
    }

    /// Copies `region` to the CPU, waiting for all work submitted before on the queue that
    /// last used `texture`. Rows are packed and keep the texture's format.
    pub fn read_texture_blocking(
        &self,
        texture: &Texture,
        region: TextureRegion,
    ) -> Result<TextureData, GpuError> {
        region.validate(texture)?;
        self.0.read_texture_blocking(&texture.0, region)
    }

    /// Copies `region` to the CPU without waiting. The copy is submitted now on the queue
    /// that last used `texture`, after the work already submitted there.
    pub fn read_texture(&self, texture: &Texture, region: TextureRegion) -> ReadFuture {
        match region.validate(texture) {
            Ok(()) => self.0.read_texture(&texture.0, region),
            Err(error) => ReadFuture::ready(Err(error)),
        }
    }

    /// Changes when the device was lost and every resource must be created again. On Metal it
    /// changes once a submitted frame fails because the GPU was removed; frames and reads then
    /// fail with [`GpuError::DeviceLost`].
    pub fn generation(&self) -> u64 {
        self.0.generation()
    }
}

/// A texture on a [`GpuDevice`].
pub struct Texture(backend::Texture);

impl Texture {
    /// The size of mip level 0.
    pub fn size(&self) -> Extent {
        self.0.desc.size
    }

    /// The texel format.
    pub fn format(&self) -> TextureFormat {
        self.0.desc.format
    }

    /// Samples per texel.
    pub fn sample_count(&self) -> u32 {
        self.0.desc.sample_count
    }

    /// Mip levels.
    pub fn mip_levels(&self) -> u32 {
        self.0.desc.mip_levels
    }

    /// Array layers.
    pub fn array_layers(&self) -> u32 {
        self.0.desc.array_layers
    }

    /// Registers this texture with `window` for `Window::paint_shader`. It must be a
    /// single-sample, sampled 2D texture in a color format.
    #[cfg(feature = "gpui")]
    pub fn import(&self, window: &gpui::Window) -> Result<gpui::TextureId, GpuError> {
        let external = self.0.external()?;
        window
            .import_texture(external)
            .map_err(|error| GpuError::InvalidArgument(format!("{error:#}")))
    }
}

/// A buffer on a [`GpuDevice`].
pub struct Buffer(backend::Buffer);

impl Buffer {
    /// The size in bytes.
    pub fn size(&self) -> u64 {
        self.0.size
    }
}

/// A sampler on a [`GpuDevice`].
pub struct Sampler(backend::Sampler);

/// A compiled shader library.
pub struct Shader(backend::Shader);

/// A render pipeline.
pub struct RenderPipeline(backend::RenderPipeline);

/// A compute pipeline.
pub struct ComputePipeline(backend::ComputePipeline);

/// Work recorded for one queue. Nothing runs until [`Self::submit`].
pub struct Frame<'a>(backend::Frame<'a>);

/// A queue of this device's that frames can start on, such as a window's.
#[derive(Clone)]
pub struct Queue(backend::Queue);

impl Frame<'_> {
    /// Writes `data` at `offset`, ordered with the rest of this frame.
    pub fn write_buffer(
        &mut self,
        buffer: &Buffer,
        offset: u64,
        data: &[u8],
    ) -> Result<(), GpuError> {
        if offset
            .checked_add(data.len() as u64)
            .is_none_or(|end| end > buffer.size())
        {
            return Err(GpuError::InvalidArgument(format!(
                "writing {} bytes at {offset} overflows a {}-byte buffer",
                data.len(),
                buffer.size()
            )));
        }
        if data.is_empty() {
            return Ok(());
        }
        self.0.write_buffer(&buffer.0, offset, data)
    }

    /// Writes `region` from `data`, whose rows are `bytes_per_row` apart, ordered with the
    /// rest of this frame.
    pub fn write_texture(
        &mut self,
        texture: &Texture,
        region: TextureRegion,
        data: &[u8],
        bytes_per_row: usize,
    ) -> Result<(), GpuError> {
        region.validate(texture)?;
        let row = region.width as usize * texture.format().bytes_per_texel();
        if bytes_per_row < row {
            return Err(GpuError::InvalidArgument(format!(
                "bytes_per_row {bytes_per_row} is less than one row of {row} bytes"
            )));
        }
        let required = bytes_per_row * (region.height as usize - 1) + row;
        if data.len() < required {
            return Err(GpuError::InvalidArgument(format!(
                "{} bytes given, the region needs {required}",
                data.len()
            )));
        }
        self.0
            .write_texture(&texture.0, region, data, bytes_per_row)
    }

    /// Copies a region between textures of the same format.
    pub fn copy_texture(
        &mut self,
        source: &Texture,
        source_region: TextureRegion,
        destination: &Texture,
        destination_origin: TextureRegion,
    ) -> Result<(), GpuError> {
        source_region.validate(source)?;
        let destination_region = TextureRegion {
            width: source_region.width,
            height: source_region.height,
            ..destination_origin
        };
        destination_region.validate(destination)?;
        if source.format() != destination.format() {
            return Err(GpuError::InvalidArgument("copy between formats".into()));
        }
        self.0
            .copy_texture(&source.0, source_region, &destination.0, destination_region)
    }

    /// Fills mip levels 1 and up from level 0.
    pub fn generate_mips(&mut self, texture: &Texture) -> Result<(), GpuError> {
        self.0.generate_mips(&texture.0)
    }

    /// Starts a render pass. It ends when the returned pass is dropped.
    pub fn render_pass(&mut self, desc: &RenderPassDesc<'_>) -> Result<RenderPass<'_>, GpuError> {
        desc.validate()?;
        self.0.render_pass(desc).map(RenderPass)
    }

    pub(crate) fn queue_key(&self) -> usize {
        self.0.queue_key()
    }

    /// Starts a compute pass. It ends when the returned pass is dropped.
    pub fn compute_pass(&mut self) -> Result<ComputePass<'_>, GpuError> {
        self.0.compute_pass().map(ComputePass)
    }

    /// Copies `region` to the CPU after the work recorded so far in this frame. The read
    /// finishes after [`Self::submit`]; dropping the frame unsubmitted fails it with
    /// [`GpuError::Dropped`].
    pub fn read_texture(&mut self, texture: &Texture, region: TextureRegion) -> ReadFuture {
        match region.validate(texture) {
            Ok(()) => self.0.read_texture(&texture.0, region),
            Err(error) => ReadFuture::ready(Err(error)),
        }
    }

    /// Commits the frame to its queue without waiting.
    pub fn submit(self) -> Result<(), GpuError> {
        self.0.submit()
    }
}

/// Draw commands into one set of attachments.
pub struct RenderPass<'a>(backend::RenderPass<'a>);

impl RenderPass<'_> {
    /// Selects the pipeline the following draws use.
    pub fn set_pipeline(&mut self, pipeline: &RenderPipeline) -> Result<(), GpuError> {
        self.0.set_pipeline(&pipeline.0)
    }

    /// Binds vertex buffer `slot` of the pipeline's layout.
    pub fn set_vertex_buffer(
        &mut self,
        slot: u32,
        buffer: &Buffer,
        offset: u64,
    ) -> Result<(), GpuError> {
        self.0.set_vertex_buffer(slot, &buffer.0, offset)
    }

    /// Binds a uniform or storage buffer to WGSL `@binding(binding)`, from `offset`.
    pub fn set_buffer(
        &mut self,
        binding: u32,
        buffer: &Buffer,
        offset: u64,
    ) -> Result<(), GpuError> {
        self.0.set_buffer(binding, &buffer.0, offset)
    }

    /// Binds a texture to WGSL `@binding(binding)`.
    pub fn set_texture(&mut self, binding: u32, texture: &Texture) -> Result<(), GpuError> {
        self.0.set_texture(binding, &texture.0)
    }

    /// Binds a sampler to WGSL `@binding(binding)`.
    pub fn set_sampler(&mut self, binding: u32, sampler: &Sampler) -> Result<(), GpuError> {
        self.0.set_sampler(binding, &sampler.0)
    }

    /// Limits drawing to `viewport`, in pixels of the attachments.
    pub fn set_viewport(&mut self, viewport: Viewport) {
        self.0.set_viewport(viewport)
    }

    /// Binds the indices of [`Self::draw_indexed`], from `offset`, which must be a multiple of 4.
    pub fn set_index_buffer(
        &mut self,
        buffer: &Buffer,
        offset: u64,
        format: IndexFormat,
    ) -> Result<(), GpuError> {
        if !offset.is_multiple_of(4) || offset >= buffer.0.size {
            return Err(GpuError::InvalidArgument(format!(
                "index buffer offset {offset} isn't a multiple of 4 inside the buffer"
            )));
        }
        self.0.set_index_buffer(&buffer.0, offset, format)
    }

    /// Draws the bound `indices`, adding `base_vertex` to each before reading vertices.
    pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32) -> Result<(), GpuError> {
        if indices.is_empty() {
            return Ok(());
        }
        self.0.draw_indexed(indices, base_vertex)
    }

    /// Draws `vertices` with the current pipeline and bindings.
    pub fn draw(&mut self, vertices: Range<u32>) -> Result<(), GpuError> {
        if vertices.is_empty() {
            return Ok(());
        }
        self.0.draw(vertices)
    }
}

/// Dispatches of compute work.
pub struct ComputePass<'a>(backend::ComputePass<'a>);

impl ComputePass<'_> {
    /// Selects the pipeline the following dispatches use.
    pub fn set_pipeline(&mut self, pipeline: &ComputePipeline) -> Result<(), GpuError> {
        self.0.set_pipeline(&pipeline.0)
    }

    /// Binds a uniform or storage buffer to WGSL `@binding(binding)`, from `offset`.
    pub fn set_buffer(
        &mut self,
        binding: u32,
        buffer: &Buffer,
        offset: u64,
    ) -> Result<(), GpuError> {
        self.0.set_buffer(binding, &buffer.0, offset)
    }

    /// Binds a sampled or storage texture to WGSL `@binding(binding)`.
    pub fn set_texture(&mut self, binding: u32, texture: &Texture) -> Result<(), GpuError> {
        self.0.set_texture(binding, &texture.0)
    }

    /// Binds a sampler to WGSL `@binding(binding)`.
    pub fn set_sampler(&mut self, binding: u32, sampler: &Sampler) -> Result<(), GpuError> {
        self.0.set_sampler(binding, &sampler.0)
    }

    /// Runs `groups` workgroups of the pipeline's `@workgroup_size`. Dispatches in one pass
    /// run in order, each seeing the writes of the ones before.
    pub fn dispatch(&mut self, groups: [u32; 3]) -> Result<(), GpuError> {
        if groups.contains(&0) {
            return Ok(());
        }
        if groups
            .iter()
            .any(|count| *count > types::MAX_DISPATCH_GROUPS)
        {
            return Err(GpuError::InvalidArgument(format!(
                "{groups:?} workgroups exceed {} along an axis",
                types::MAX_DISPATCH_GROUPS
            )));
        }
        self.0.dispatch(groups)
    }
}
