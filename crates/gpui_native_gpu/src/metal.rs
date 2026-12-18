use crate::{
    AddressMode, BlendFactor, BlendOp, BufferDesc, BufferUsage, Capabilities, CompareFunction,
    ComputePipelineDesc, CullMode, FilterMode, FrontFace, GpuError, IndexFormat, Limits, LoadOp,
    ReadFuture, RenderPassDesc, RenderPipelineDesc, SamplerDesc, ShaderSource, StoreOp,
    TextureData, TextureDesc, TextureFormat, TextureRegion, TextureUsage, Topology, VertexFormat,
    Viewport,
    read::ReadCompleter,
    shader::{Binding, BindingKind, ParsedShader, VERTEX_BUFFER_TOP},
    types::{MAX_COLOR_ATTACHMENTS, MAX_DISPATCH_GROUPS, TextureInfo},
};
use block2::RcBlock;
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_foundation::{NSRange, NSString};
use objc2_metal::{
    MTLBlendFactor, MTLBlendOperation, MTLBlitCommandEncoder, MTLBuffer, MTLClearColor,
    MTLCommandBuffer, MTLCommandBufferError, MTLCommandBufferStatus, MTLCommandEncoder,
    MTLCommandQueue, MTLCompareFunction, MTLComputeCommandEncoder, MTLComputePipelineDescriptor,
    MTLComputePipelineState, MTLCullMode, MTLDepthStencilDescriptor, MTLDepthStencilState,
    MTLDevice, MTLGPUFamily, MTLIndexType, MTLLibrary, MTLLoadAction, MTLOrigin, MTLPipelineOption,
    MTLPixelFormat, MTLPrimitiveType, MTLReadWriteTextureTier, MTLRenderCommandEncoder,
    MTLRenderPassDescriptor, MTLRenderPipelineDescriptor, MTLRenderPipelineState, MTLResource,
    MTLResourceOptions, MTLSamplerAddressMode, MTLSamplerDescriptor, MTLSamplerMinMagFilter,
    MTLSamplerMipFilter, MTLSamplerState, MTLSize, MTLStorageMode, MTLStoreAction, MTLTexture,
    MTLTextureDescriptor, MTLTextureType, MTLTextureUsage, MTLVertexDescriptor, MTLVertexFormat,
    MTLVertexStepFunction, MTLViewport, MTLWinding,
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::VecDeque,
    marker::PhantomData,
    ops::Range,
    ptr::{self, NonNull},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

type MtlDevice = Retained<ProtocolObject<dyn MTLDevice>>;
type MtlQueue = Retained<ProtocolObject<dyn MTLCommandQueue>>;
type MtlTexture = Retained<ProtocolObject<dyn MTLTexture>>;
type MtlBuffer = Retained<ProtocolObject<dyn MTLBuffer>>;
type MtlCommandBuffer = Retained<ProtocolObject<dyn MTLCommandBuffer>>;

const MAX_TEXTURE_DIMENSION: u32 = 16384;
const UNIFORM_OFFSET_ALIGNMENT: u64 = 256;
const MIN_STAGING_BYTES: usize = 64 << 10;
const STAGING_POOL_BYTES: usize = 64 << 20;

fn backend_error(context: &str) -> impl FnOnce() -> GpuError + '_ {
    move || GpuError::Backend(format!("Metal: {context} failed"))
}

fn command_status(buffer: &ProtocolObject<dyn MTLCommandBuffer>) -> Result<(), GpuError> {
    if buffer.status() != MTLCommandBufferStatus::Error {
        return Ok(());
    }
    match buffer.error() {
        Some(error) if error.code() == MTLCommandBufferError::DeviceRemoved.0 as isize => {
            Err(GpuError::DeviceLost)
        }
        error => Err(GpuError::Backend(format!(
            "Metal: a command buffer failed: {:?}",
            error.map(|error| error.localizedDescription().to_string())
        ))),
    }
}

fn mark_lost(error: &GpuError, lost: &AtomicBool) {
    if matches!(error, GpuError::DeviceLost) {
        lost.store(true, Ordering::Relaxed);
    }
}

fn find_binding(
    shader: Option<&ParsedShader>,
    binding: u32,
    accepts: impl Fn(BindingKind) -> bool,
) -> Result<Binding, GpuError> {
    let shader = shader.ok_or_else(|| {
        GpuError::InvalidArgument("set a pipeline before binding resources".into())
    })?;
    let entry = shader.binding(binding).copied().ok_or_else(|| {
        GpuError::InvalidArgument(format!("the shader has no @binding({binding})"))
    })?;
    if !accepts(entry.kind) {
        return Err(GpuError::InvalidArgument(format!(
            "@binding({binding}) is a {:?} binding",
            entry.kind
        )));
    }
    Ok(entry)
}

fn buffer_binding(
    shader: Option<&ParsedShader>,
    binding: u32,
    buffer: &Buffer,
    offset: u64,
) -> Result<Binding, GpuError> {
    let entry = find_binding(shader, binding, |kind| {
        matches!(kind, BindingKind::Uniform | BindingKind::Storage { .. })
    })?;
    let usage = match entry.kind {
        BindingKind::Uniform => BufferUsage::UNIFORM,
        _ => BufferUsage::STORAGE,
    };
    if !buffer.usage.contains(usage) || offset >= buffer.size {
        return Err(GpuError::InvalidArgument(format!(
            "@binding({binding}) needs a {usage:?} buffer and an offset inside it"
        )));
    }
    if entry.kind == BindingKind::Uniform && !offset.is_multiple_of(UNIFORM_OFFSET_ALIGNMENT) {
        return Err(GpuError::InvalidArgument(format!(
            "uniform offsets are multiples of {UNIFORM_OFFSET_ALIGNMENT}"
        )));
    }
    Ok(entry)
}

fn texture_binding(
    shader: Option<&ParsedShader>,
    binding: u32,
    texture: &Texture,
) -> Result<Binding, GpuError> {
    let entry = find_binding(shader, binding, |kind| {
        matches!(
            kind,
            BindingKind::Texture | BindingKind::StorageTexture { .. }
        )
    })?;
    let fits = match entry.kind {
        BindingKind::StorageTexture { format, .. } => {
            texture.desc.usage.contains(TextureUsage::STORAGE) && texture.desc.format == format
        }
        _ => {
            texture.desc.usage.contains(TextureUsage::SAMPLED)
                && texture.desc.sample_count == 1
                && !texture.desc.format.is_depth()
        }
    };
    if !fits {
        return Err(GpuError::InvalidArgument(format!(
            "@binding({binding}) is a {:?} binding, not for a {:?} texture with usage {:?}",
            entry.kind, texture.desc.format, texture.desc.usage
        )));
    }
    if !entry.arrayed && texture.desc.array_layers > 1 {
        return Err(GpuError::InvalidArgument(format!(
            "@binding({binding}) takes a single-layer texture, not an array of {}",
            texture.desc.array_layers
        )));
    }
    Ok(entry)
}

fn claim(last_queue: &RefCell<Option<MtlQueue>>, queue: &MtlQueue) -> Result<(), GpuError> {
    let mut last = last_queue.borrow_mut();
    match &*last {
        Some(last) if !ptr::eq(&**last, &**queue) => Err(GpuError::QueueMismatch),
        Some(_) => Ok(()),
        None => {
            *last = Some(queue.clone());
            Ok(())
        }
    }
}

#[derive(Default)]
struct StagingPool {
    free: VecDeque<MtlBuffer>,
    bytes: usize,
}

#[derive(Clone, Default)]
struct Staging(Arc<Mutex<StagingPool>>);

impl Staging {
    fn lock(&self) -> std::sync::MutexGuard<'_, StagingPool> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn take(
        &self,
        device: &ProtocolObject<dyn MTLDevice>,
        length: usize,
    ) -> Result<StagingBuffer, GpuError> {
        let reused = {
            let mut pool = self.lock();
            let fits = |buffer: &MtlBuffer| {
                (length..=length.max(MIN_STAGING_BYTES) * 2).contains(&buffer.length())
            };
            let best = pool
                .free
                .iter()
                .enumerate()
                .filter(|(_, buffer)| fits(buffer))
                .min_by_key(|(_, buffer)| buffer.length())
                .map(|(index, _)| index);
            best.and_then(|index| pool.free.remove(index))
                .inspect(|buffer| {
                    pool.bytes -= buffer.length();
                })
        };
        let buffer = match reused {
            Some(buffer) => buffer,
            None => device
                .newBufferWithLength_options(
                    length.next_power_of_two().max(MIN_STAGING_BYTES),
                    MTLResourceOptions::StorageModeShared,
                )
                .ok_or_else(backend_error("creating a read buffer"))?,
        };
        Ok(StagingBuffer {
            buffer: Some(buffer),
            pool: self.clone(),
        })
    }

    fn give_back(&self, buffer: MtlBuffer) {
        let length = buffer.length();
        if length > STAGING_POOL_BYTES {
            return;
        }
        let mut pool = self.lock();
        while pool.bytes + length > STAGING_POOL_BYTES {
            let Some(oldest) = pool.free.pop_front() else {
                break;
            };
            pool.bytes -= oldest.length();
        }
        pool.bytes += length;
        pool.free.push_back(buffer);
    }
}

struct StagingBuffer {
    buffer: Option<MtlBuffer>,
    pool: Staging,
}

impl StagingBuffer {
    fn raw(&self) -> &MtlBuffer {
        self.buffer.as_ref().expect("held until dropped")
    }
}

impl Drop for StagingBuffer {
    fn drop(&mut self) {
        if let Some(buffer) = self.buffer.take() {
            self.pool.give_back(buffer);
        }
    }
}

struct DeviceInner {
    device: MtlDevice,
    default_queue: MtlQueue,
    memoryless: bool,
    read_write_tier: MTLReadWriteTextureTier,
    staging: Staging,
    lost: Arc<AtomicBool>,
}

#[derive(Clone)]
pub(crate) struct Device(Rc<DeviceInner>);

impl Device {
    #[cfg(feature = "gpui")]
    pub(crate) fn for_window(window: &gpui::Window) -> Result<Self, GpuError> {
        match window.gpu_context() {
            Some(gpui::GpuContext::Metal { device, queue }) => Self::from_raw(device, queue),
            _ => Err(GpuError::NoContext),
        }
    }

    pub(crate) fn from_raw(device: MtlDevice, queue: MtlQueue) -> Result<Self, GpuError> {
        if !ptr::eq(
            ptr::from_ref(&*queue.device()).cast::<u8>(),
            ptr::from_ref(&*device).cast::<u8>(),
        ) {
            return Err(GpuError::DeviceMismatch);
        }
        let memoryless = !cfg!(target_abi = "sim") && device.supportsFamily(MTLGPUFamily::Apple2);
        let read_write_tier = device.readWriteTextureSupport();
        Ok(Self(Rc::new(DeviceInner {
            device,
            default_queue: queue,
            memoryless,
            read_write_tier,
            staging: Staging::default(),
            lost: Arc::default(),
        })))
    }

    pub(crate) fn limits(&self) -> Limits {
        Limits {
            max_texture_dimension_2d: MAX_TEXTURE_DIMENSION,
            max_texture_array_layers: 2048,
            uniform_offset_alignment: UNIFORM_OFFSET_ALIGNMENT,
            max_color_attachments: MAX_COLOR_ATTACHMENTS,
            max_dispatch_groups: MAX_DISPATCH_GROUPS,
        }
    }

    pub(crate) fn capabilities(&self) -> Capabilities {
        Capabilities {
            compute: true,
            transient_attachments: self.0.memoryless,
            read_write_storage_textures: self.0.read_write_tier == MTLReadWriteTextureTier::Tier2,
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        u64::from(self.is_lost())
    }

    fn is_lost(&self) -> bool {
        self.0.lost.load(Ordering::Relaxed)
    }

    fn frame(&self, queue: MtlQueue) -> Result<Frame<'_>, GpuError> {
        if self.is_lost() {
            return Err(GpuError::DeviceLost);
        }
        Frame::new(queue, self.0.staging.clone(), self.0.lost.clone())
    }

    pub(crate) fn create_texture(&self, desc: &TextureDesc<'_>) -> Result<Texture, GpuError> {
        let descriptor = MTLTextureDescriptor::new();
        let texture_type = match (desc.sample_count, desc.array_layers) {
            (1, 1) => MTLTextureType::Type2D,
            (1, _) => MTLTextureType::Type2DArray,
            _ => MTLTextureType::Type2DMultisample,
        };
        descriptor.setTextureType(texture_type);
        let mut usage = MTLTextureUsage::empty();
        if desc.usage.contains(TextureUsage::SAMPLED) {
            usage |= MTLTextureUsage::ShaderRead;
        }
        if desc.usage.contains(TextureUsage::RENDER_TARGET) {
            usage |= MTLTextureUsage::RenderTarget;
        }
        if desc.usage.contains(TextureUsage::STORAGE) {
            usage |= MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite;
        }
        descriptor.setUsage(usage);
        descriptor.setPixelFormat(pixel_format(desc.format));
        descriptor.setStorageMode(if desc.transient && self.0.memoryless {
            MTLStorageMode::Memoryless
        } else {
            MTLStorageMode::Private
        });
        // SAFETY: `TextureDesc::validate` bounded every dimension, count and level by the limits.
        unsafe {
            descriptor.setWidth(desc.size.width as usize);
            descriptor.setHeight(desc.size.height as usize);
            descriptor.setMipmapLevelCount(desc.mip_levels as usize);
            descriptor.setArrayLength(desc.array_layers as usize);
            descriptor.setSampleCount(desc.sample_count as usize);
        }
        let raw = self
            .0
            .device
            .newTextureWithDescriptor(&descriptor)
            .ok_or_else(backend_error("creating a texture"))?;
        if let Some(label) = desc.label {
            raw.setLabel(Some(&NSString::from_str(label)));
        }
        Ok(Texture {
            raw,
            desc: TextureInfo::from(desc),
            last_queue: RefCell::new(None),
            array_view: OnceCell::new(),
        })
    }

    pub(crate) fn create_buffer(
        &self,
        desc: &BufferDesc<'_>,
        contents: Option<&[u8]>,
    ) -> Result<Buffer, GpuError> {
        let raw = self
            .0
            .device
            .newBufferWithLength_options(desc.size as usize, MTLResourceOptions::StorageModeShared)
            .ok_or_else(backend_error("creating a buffer"))?;
        // SAFETY: The shared buffer is `desc.size` bytes, no GPU work uses it yet, and the caller
        // checked that `contents` fits.
        unsafe {
            let destination = raw.contents().as_ptr().cast::<u8>();
            ptr::write_bytes(destination, 0, desc.size as usize);
            if let Some(contents) = contents {
                ptr::copy_nonoverlapping(contents.as_ptr(), destination, contents.len());
            }
        }
        if let Some(label) = desc.label {
            raw.setLabel(Some(&NSString::from_str(label)));
        }
        Ok(Buffer {
            raw,
            size: desc.size,
            usage: desc.usage,
            last_queue: RefCell::new(None),
        })
    }

    pub(crate) fn create_sampler(&self, desc: &SamplerDesc) -> Result<Sampler, GpuError> {
        let filter = |mode| match mode {
            FilterMode::Nearest => MTLSamplerMinMagFilter::Nearest,
            FilterMode::Linear => MTLSamplerMinMagFilter::Linear,
        };
        let address = match desc.address_mode {
            AddressMode::ClampToEdge => MTLSamplerAddressMode::ClampToEdge,
            AddressMode::Repeat => MTLSamplerAddressMode::Repeat,
        };
        let descriptor = MTLSamplerDescriptor::new();
        descriptor.setMagFilter(filter(desc.mag_filter));
        descriptor.setMinFilter(filter(desc.min_filter));
        descriptor.setMipFilter(match desc.mip_filter {
            None => MTLSamplerMipFilter::NotMipmapped,
            Some(FilterMode::Nearest) => MTLSamplerMipFilter::Nearest,
            Some(FilterMode::Linear) => MTLSamplerMipFilter::Linear,
        });
        descriptor.setSAddressMode(address);
        descriptor.setTAddressMode(address);
        let raw = self
            .0
            .device
            .newSamplerStateWithDescriptor(&descriptor)
            .ok_or_else(backend_error("creating a sampler"))?;
        Ok(Sampler { raw })
    }

    pub(crate) fn create_shader(&self, source: &ShaderSource) -> Result<Shader, GpuError> {
        let shader_error = |message: String| GpuError::Shader {
            name: source.name.to_string(),
            message,
        };
        let parsed = ParsedShader::new(source.name, source.wgsl).map_err(shader_error)?;
        let tier = self.0.read_write_tier;
        let supported = |format| match format {
            TextureFormat::R32Float => tier != MTLReadWriteTextureTier::TierNone,
            _ => tier == MTLReadWriteTextureTier::Tier2,
        };
        if !parsed.read_write_storage_formats().all(supported) {
            return Err(GpuError::Unsupported("read-write storage textures"));
        }
        let (msl, names) = parsed.to_msl().map_err(shader_error)?;
        let library = match source.binaries.first() {
            Some((_, metallib)) => {
                let data = dispatch2::DispatchData::from_static_bytes(metallib);
                self.0
                    .device
                    .newLibraryWithData_error(&data)
                    .map_err(|error| shader_error(error.localizedDescription().to_string()))?
            }
            None => compile_at_runtime(&self.0.device, source.name, &msl).map_err(shader_error)?,
        };
        Ok(Shader {
            name: source.name.to_string(),
            library,
            parsed: Rc::new(parsed),
            names,
        })
    }

    pub(crate) fn create_render_pipeline(
        &self,
        desc: &RenderPipelineDesc<'_>,
    ) -> Result<RenderPipeline, GpuError> {
        let shader = &desc.shader.0;
        let pipeline_error = |message: String| GpuError::Shader {
            name: shader.name.clone(),
            message,
        };
        let vertex = shader.function(desc.vertex_entry, naga::ShaderStage::Vertex)?;
        let fragment = shader.function(desc.fragment_entry, naga::ShaderStage::Fragment)?;

        let descriptor = MTLRenderPipelineDescriptor::new();
        if let Some(label) = desc.label {
            descriptor.setLabel(Some(&NSString::from_str(label)));
        }
        descriptor.setVertexFunction(Some(&vertex));
        descriptor.setFragmentFunction(Some(&fragment));
        descriptor.setRasterSampleCount(desc.sample_count.max(1) as usize);

        let vertex_descriptor = MTLVertexDescriptor::new();
        for (slot, layout) in desc.vertex_buffers.iter().enumerate() {
            let buffer_index = (VERTEX_BUFFER_TOP - slot as u32) as usize;
            // SAFETY: Buffer indices stay within Metal's 31 slots and attribute locations
            // within its 31 attributes, checked below.
            unsafe {
                let buffer_layout = vertex_descriptor
                    .layouts()
                    .objectAtIndexedSubscript(buffer_index);
                buffer_layout.setStride(layout.stride as usize);
                buffer_layout.setStepFunction(MTLVertexStepFunction::PerVertex);
                for attribute in layout.attributes {
                    if attribute.location > 30 {
                        return Err(GpuError::InvalidArgument(format!(
                            "vertex location {} is above 30",
                            attribute.location
                        )));
                    }
                    let entry = vertex_descriptor
                        .attributes()
                        .objectAtIndexedSubscript(attribute.location as usize);
                    entry.setFormat(vertex_format(attribute.format));
                    entry.setOffset(attribute.offset as usize);
                    entry.setBufferIndex(buffer_index);
                }
            }
        }
        descriptor.setVertexDescriptor(Some(&vertex_descriptor));

        for (index, target) in desc.color_targets.iter().enumerate() {
            // SAFETY: The count of color targets was checked against `max_color_attachments`.
            let attachment = unsafe {
                descriptor
                    .colorAttachments()
                    .objectAtIndexedSubscript(index)
            };
            attachment.setPixelFormat(pixel_format(target.format));
            if let Some(blend) = target.blend {
                attachment.setBlendingEnabled(true);
                attachment.setSourceRGBBlendFactor(blend_factor(blend.color.src));
                attachment.setDestinationRGBBlendFactor(blend_factor(blend.color.dst));
                attachment.setRgbBlendOperation(blend_op(blend.color.op));
                attachment.setSourceAlphaBlendFactor(blend_factor(blend.alpha.src));
                attachment.setDestinationAlphaBlendFactor(blend_factor(blend.alpha.dst));
                attachment.setAlphaBlendOperation(blend_op(blend.alpha.op));
            }
        }
        let depth_state = match desc.depth {
            Some(depth) => {
                descriptor.setDepthAttachmentPixelFormat(pixel_format(depth.format));
                let depth_descriptor = MTLDepthStencilDescriptor::new();
                depth_descriptor.setDepthCompareFunction(compare_function(depth.compare));
                depth_descriptor.setDepthWriteEnabled(depth.write);
                Some(
                    self.0
                        .device
                        .newDepthStencilStateWithDescriptor(&depth_descriptor)
                        .ok_or_else(backend_error("creating a depth state"))?,
                )
            }
            None => None,
        };
        let state = self
            .0
            .device
            .newRenderPipelineStateWithDescriptor_error(&descriptor)
            .map_err(|error| pipeline_error(error.localizedDescription().to_string()))?;
        Ok(RenderPipeline(Rc::new(PipelineInner {
            state,
            depth_state,
            shader: shader.parsed.clone(),
            primitive: match desc.topology {
                Topology::TriangleList => MTLPrimitiveType::Triangle,
                Topology::TriangleStrip => MTLPrimitiveType::TriangleStrip,
            },
            cull_mode: match desc.cull_mode {
                CullMode::None => MTLCullMode::None,
                CullMode::Front => MTLCullMode::Front,
                CullMode::Back => MTLCullMode::Back,
            },
            winding: match desc.front_face {
                FrontFace::Ccw => MTLWinding::CounterClockwise,
                FrontFace::Cw => MTLWinding::Clockwise,
            },
            vertex_buffers: desc.vertex_buffers.len() as u32,
            attachments: Attachments {
                colors: desc
                    .color_targets
                    .iter()
                    .map(|target| target.format)
                    .collect(),
                depth: desc.depth.map(|depth| depth.format),
                samples: desc.sample_count.max(1),
            },
        })))
    }

    pub(crate) fn create_compute_pipeline(
        &self,
        desc: &ComputePipelineDesc<'_>,
    ) -> Result<ComputePipeline, GpuError> {
        let shader = &desc.shader.0;
        let pipeline_error = |message: String| GpuError::Shader {
            name: shader.name.clone(),
            message,
        };
        let workgroup = shader
            .parsed
            .workgroup_size(desc.entry)
            .map_err(pipeline_error)?;
        let function = shader.function(desc.entry, naga::ShaderStage::Compute)?;
        let descriptor = MTLComputePipelineDescriptor::new();
        if let Some(label) = desc.label {
            descriptor.setLabel(Some(&NSString::from_str(label)));
        }
        descriptor.setComputeFunction(Some(&function));
        let state = self
            .0
            .device
            .newComputePipelineStateWithDescriptor_options_reflection_error(
                &descriptor,
                MTLPipelineOption::None,
                None,
            )
            .map_err(|error| pipeline_error(error.localizedDescription().to_string()))?;
        let invocations = workgroup.iter().product::<u32>() as usize;
        if invocations > state.maxTotalThreadsPerThreadgroup() {
            return Err(pipeline_error(format!(
                "{invocations} invocations per workgroup exceed this device's {}",
                state.maxTotalThreadsPerThreadgroup()
            )));
        }
        let workgroup_memory = shader.parsed.workgroup_memory(desc.entry);
        let total = workgroup_memory.iter().sum::<u64>();
        let max = self.0.device.maxThreadgroupMemoryLength() as u64;
        if total > max {
            return Err(pipeline_error(format!(
                "{total} bytes of workgroup memory exceed this device's {max}"
            )));
        }
        Ok(ComputePipeline(Rc::new(ComputeInner {
            state,
            shader: shader.parsed.clone(),
            workgroup,
            workgroup_memory,
        })))
    }

    #[cfg(feature = "gpui")]
    pub(crate) fn window_queue(&self, window: &gpui::Window) -> Result<Queue, GpuError> {
        match window.gpu_context() {
            Some(gpui::GpuContext::Metal { device, queue }) => {
                if !ptr::eq(
                    ptr::from_ref(&*device).cast::<u8>(),
                    ptr::from_ref(&*self.0.device).cast::<u8>(),
                ) {
                    return Err(GpuError::DeviceMismatch);
                }
                Ok(Queue(queue))
            }
            _ => Err(GpuError::NoContext),
        }
    }

    pub(crate) fn begin_frame_on(&self, queue: &Queue) -> Result<Frame<'_>, GpuError> {
        if !ptr::eq(
            ptr::from_ref(&*queue.0.device()).cast::<u8>(),
            ptr::from_ref(&*self.0.device).cast::<u8>(),
        ) {
            return Err(GpuError::DeviceMismatch);
        }
        self.frame(queue.0.clone())
    }

    pub(crate) fn begin_default_frame(&self) -> Result<Frame<'_>, GpuError> {
        self.frame(self.0.default_queue.clone())
    }

    fn queue_for(&self, texture: &Texture) -> MtlQueue {
        texture
            .last_queue
            .borrow()
            .clone()
            .unwrap_or_else(|| self.0.default_queue.clone())
    }

    pub(crate) fn read_texture(&self, texture: &Texture, region: TextureRegion) -> ReadFuture {
        let read = || {
            let mut frame = self.frame(self.queue_for(texture))?;
            let future = frame.read_texture(texture, region);
            frame.submit()?;
            Ok(future)
        };
        read().unwrap_or_else(|error| ReadFuture::ready(Err(error)))
    }

    pub(crate) fn read_texture_blocking(
        &self,
        texture: &Texture,
        region: TextureRegion,
    ) -> Result<TextureData, GpuError> {
        let mut frame = self.frame(self.queue_for(texture))?;
        let read = frame.encode_read(texture, region)?;
        let command_buffer = frame.finish()?;
        command_buffer.commit();
        command_buffer.waitUntilCompleted();
        command_status(&command_buffer).inspect_err(|error| mark_lost(error, &self.0.lost))?;
        Ok(read.data())
    }
}

#[cfg(feature = "runtime_shaders")]
fn compile_at_runtime(
    device: &ProtocolObject<dyn MTLDevice>,
    _name: &str,
    msl: &str,
) -> Result<Retained<ProtocolObject<dyn MTLLibrary>>, String> {
    let options = objc2_metal::MTLCompileOptions::new();
    #[allow(deprecated)]
    options.setFastMathEnabled(false);
    device
        .newLibraryWithSource_options_error(&NSString::from_str(msl), Some(&options))
        .map_err(|error| error.localizedDescription().to_string())
}

#[cfg(not(feature = "runtime_shaders"))]
fn compile_at_runtime(
    _: &ProtocolObject<dyn MTLDevice>,
    name: &str,
    _: &str,
) -> Result<Retained<ProtocolObject<dyn MTLLibrary>>, String> {
    panic!(
        "shader {name} has no precompiled metallib: compile it with gpui_native_gpu::build \
         or enable the runtime_shaders feature"
    )
}

#[derive(Clone)]
pub(crate) struct Queue(MtlQueue);

pub(crate) struct Texture {
    raw: MtlTexture,
    pub(crate) desc: TextureInfo,
    last_queue: RefCell<Option<MtlQueue>>,
    array_view: OnceCell<MtlTexture>,
}

impl Texture {
    fn for_binding(&self, entry: &Binding) -> Result<&MtlTexture, GpuError> {
        if !entry.arrayed || self.raw.textureType() == MTLTextureType::Type2DArray {
            return Ok(&self.raw);
        }
        if let Some(view) = self.array_view.get() {
            return Ok(view);
        }
        // SAFETY: A one-layer 2D texture can be viewed as a 2D array with the same format,
        // levels and layer.
        let view = unsafe {
            self.raw
                .newTextureViewWithPixelFormat_textureType_levels_slices(
                    self.raw.pixelFormat(),
                    MTLTextureType::Type2DArray,
                    NSRange::new(0, self.raw.mipmapLevelCount()),
                    NSRange::new(0, 1),
                )
        }
        .ok_or_else(backend_error("creating an array view of a texture"))?;
        Ok(self.array_view.get_or_init(|| view))
    }

    #[cfg(feature = "gpui")]
    pub(crate) fn external(&self) -> Result<gpui::ExternalTexture, GpuError> {
        Ok(gpui::ExternalTexture::Metal(self.raw.clone()))
    }
}

pub(crate) struct Buffer {
    raw: MtlBuffer,
    pub(crate) size: u64,
    usage: BufferUsage,
    last_queue: RefCell<Option<MtlQueue>>,
}

pub(crate) struct Sampler {
    raw: Retained<ProtocolObject<dyn MTLSamplerState>>,
}

pub(crate) struct Shader {
    name: String,
    library: Retained<ProtocolObject<dyn MTLLibrary>>,
    parsed: Rc<ParsedShader>,
    names: Vec<(String, String)>,
}

impl Shader {
    fn function(
        &self,
        entry: &str,
        stage: naga::ShaderStage,
    ) -> Result<Retained<ProtocolObject<dyn objc2_metal::MTLFunction>>, GpuError> {
        let error = |message: String| GpuError::Shader {
            name: self.name.clone(),
            message,
        };
        if self.parsed.stage(entry) != Some(stage) {
            return Err(error(format!("no {stage:?} entry point named {entry}")));
        }
        let (_, translated) = self
            .names
            .iter()
            .find(|(name, _)| name == entry)
            .ok_or_else(|| error(format!("entry point {entry} wasn't translated")))?;
        self.library
            .newFunctionWithName(&NSString::from_str(translated))
            .ok_or_else(|| error(format!("the library has no function {translated}")))
    }
}

#[derive(Clone, PartialEq)]
struct Attachments {
    colors: Vec<TextureFormat>,
    depth: Option<TextureFormat>,
    samples: u32,
}

struct PipelineInner {
    state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    depth_state: Option<Retained<ProtocolObject<dyn MTLDepthStencilState>>>,
    shader: Rc<ParsedShader>,
    primitive: MTLPrimitiveType,
    cull_mode: MTLCullMode,
    winding: MTLWinding,
    vertex_buffers: u32,
    attachments: Attachments,
}

pub(crate) struct RenderPipeline(Rc<PipelineInner>);

struct ComputeInner {
    state: Retained<ProtocolObject<dyn MTLComputePipelineState>>,
    shader: Rc<ParsedShader>,
    workgroup: [u32; 3],
    workgroup_memory: Vec<u64>,
}

pub(crate) struct ComputePipeline(Rc<ComputeInner>);

struct PendingRead {
    staging: StagingBuffer,
    width: u32,
    height: u32,
    format: TextureFormat,
}

impl PendingRead {
    fn data(&self) -> TextureData {
        let length = self.width as usize * self.height as usize * self.format.bytes_per_texel();
        // SAFETY: The copy into the shared buffer finished and it holds `length` packed bytes.
        let bytes = unsafe {
            std::slice::from_raw_parts(self.staging.raw().contents().as_ptr().cast::<u8>(), length)
                .to_vec()
        };
        TextureData {
            width: self.width,
            height: self.height,
            format: self.format,
            bytes,
        }
    }
}

pub(crate) struct Frame<'a> {
    queue: MtlQueue,
    command_buffer: MtlCommandBuffer,
    blit: Option<Retained<ProtocolObject<dyn MTLBlitCommandEncoder>>>,
    reads: Vec<(PendingRead, ReadCompleter)>,
    staging: Staging,
    lost: Arc<AtomicBool>,
    _device: PhantomData<&'a Device>,
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        self.end_blit();
    }
}

impl Frame<'_> {
    fn new(queue: MtlQueue, staging: Staging, lost: Arc<AtomicBool>) -> Result<Self, GpuError> {
        let command_buffer = queue
            .commandBuffer()
            .ok_or_else(backend_error("creating a command buffer"))?;
        Ok(Self {
            queue,
            command_buffer,
            blit: None,
            reads: Vec::new(),
            staging,
            lost,
            _device: PhantomData,
        })
    }

    pub(crate) fn queue_key(&self) -> usize {
        ptr::from_ref(&*self.queue).addr()
    }

    fn claim_texture(&self, texture: &Texture) -> Result<(), GpuError> {
        claim(&texture.last_queue, &self.queue)
    }

    fn blit(&mut self) -> Result<&ProtocolObject<dyn MTLBlitCommandEncoder>, GpuError> {
        if self.blit.is_none() {
            self.blit = Some(
                self.command_buffer
                    .blitCommandEncoder()
                    .ok_or_else(backend_error("creating a blit encoder"))?,
            );
        }
        Ok(self.blit.as_deref().expect("set above"))
    }

    fn end_blit(&mut self) {
        if let Some(blit) = self.blit.take() {
            blit.endEncoding();
        }
    }

    fn encode_read(
        &mut self,
        texture: &Texture,
        region: TextureRegion,
    ) -> Result<PendingRead, GpuError> {
        self.claim_texture(texture)?;
        let row = region.width as usize * texture.desc.format.bytes_per_texel();
        let length = row * region.height as usize;
        let staging = self.staging.take(&self.command_buffer.device(), length)?;
        let blit = self.blit()?;
        // SAFETY: The region lies within the texture and the buffer holds `height` packed rows.
        unsafe {
            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage(
                &texture.raw,
                region.layer as usize,
                region.mip as usize,
                origin(region),
                size(region),
                staging.raw(),
                0,
                row,
                length,
            );
        }
        Ok(PendingRead {
            staging,
            width: region.width,
            height: region.height,
            format: texture.desc.format,
        })
    }

    pub(crate) fn read_texture(&mut self, texture: &Texture, region: TextureRegion) -> ReadFuture {
        match self.encode_read(texture, region) {
            Ok(read) => {
                let (future, completer) = ReadFuture::pending();
                self.reads.push((read, completer));
                future
            }
            Err(error) => ReadFuture::ready(Err(error)),
        }
    }

    pub(crate) fn compute_pass(&mut self) -> Result<ComputePass<'_>, GpuError> {
        self.end_blit();
        let encoder = self
            .command_buffer
            .computeCommandEncoder()
            .ok_or_else(backend_error("creating a compute encoder"))?;
        Ok(ComputePass {
            encoder,
            queue: self.queue.clone(),
            pipeline: None,
            sizes: BufferSizeTable::default(),
            _frame: PhantomData,
        })
    }

    fn finish(mut self) -> Result<MtlCommandBuffer, GpuError> {
        self.end_blit();
        Ok(self.command_buffer.clone())
    }

    fn staging(&self, data: &[u8]) -> Result<MtlBuffer, GpuError> {
        let device = self.command_buffer.device();
        // SAFETY: `data` is a live slice of `data.len()` bytes, which Metal copies.
        unsafe {
            device.newBufferWithBytes_length_options(
                NonNull::new(data.as_ptr().cast_mut())
                    .expect("slices are non-null")
                    .cast(),
                data.len(),
                MTLResourceOptions::StorageModeShared,
            )
        }
        .ok_or_else(backend_error("creating a staging buffer"))
    }

    pub(crate) fn write_buffer(
        &mut self,
        buffer: &Buffer,
        offset: u64,
        data: &[u8],
    ) -> Result<(), GpuError> {
        claim(&buffer.last_queue, &self.queue)?;
        let staging = self.staging(data)?;
        let blit = self.blit()?;
        // SAFETY: The caller checked that `offset + data.len()` lies within the buffer.
        unsafe {
            blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(
                &staging,
                0,
                &buffer.raw,
                offset as usize,
                data.len(),
            );
        }
        Ok(())
    }

    pub(crate) fn write_texture(
        &mut self,
        texture: &Texture,
        region: TextureRegion,
        data: &[u8],
        bytes_per_row: usize,
    ) -> Result<(), GpuError> {
        self.claim_texture(texture)?;
        let texel = texture.desc.format.bytes_per_texel();
        let row = region.width as usize * texel;
        let height = region.height as usize;
        let (staging, source_row) = if bytes_per_row.is_multiple_of(texel)
            && bytes_per_row - row <= row
        {
            let used = bytes_per_row * (height - 1) + row;
            (self.staging(&data[..used])?, bytes_per_row)
        } else {
            let staging = self
                .command_buffer
                .device()
                .newBufferWithLength_options(row * height, MTLResourceOptions::StorageModeShared)
                .ok_or_else(backend_error("creating a staging buffer"))?;
            let contents = staging.contents().cast::<u8>();
            for (index, line) in data.chunks(bytes_per_row).take(height).enumerate() {
                // SAFETY: The buffer holds `height` packed rows of `row` bytes, and every line
                // holds at least `row` bytes.
                unsafe {
                    ptr::copy_nonoverlapping(
                        line.as_ptr(),
                        contents.as_ptr().add(index * row),
                        row,
                    );
                }
            }
            (staging, row)
        };
        let blit = self.blit()?;
        // SAFETY: The region lies within the texture and the staging buffer holds its rows,
        // `source_row` bytes apart.
        unsafe {
            blit.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                &staging,
                0,
                source_row,
                source_row * height,
                size(region),
                &texture.raw,
                region.layer as usize,
                region.mip as usize,
                origin(region),
            );
        }
        Ok(())
    }

    pub(crate) fn copy_texture(
        &mut self,
        source: &Texture,
        source_region: TextureRegion,
        destination: &Texture,
        destination_region: TextureRegion,
    ) -> Result<(), GpuError> {
        self.claim_texture(source)?;
        self.claim_texture(destination)?;
        let blit = self.blit()?;
        // SAFETY: Both regions were checked against their textures and have the same size.
        unsafe {
            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                &source.raw,
                source_region.layer as usize,
                source_region.mip as usize,
                origin(source_region),
                size(source_region),
                &destination.raw,
                destination_region.layer as usize,
                destination_region.mip as usize,
                origin(destination_region),
            );
        }
        Ok(())
    }

    pub(crate) fn generate_mips(&mut self, texture: &Texture) -> Result<(), GpuError> {
        if texture.desc.mip_levels == 1 {
            return Ok(());
        }
        if !texture
            .desc
            .usage
            .contains(TextureUsage::RENDER_TARGET | TextureUsage::SAMPLED)
            || texture.desc.format.is_depth()
        {
            return Err(GpuError::InvalidArgument(
                "mips are generated for sampled color render targets".into(),
            ));
        }
        self.claim_texture(texture)?;
        self.blit()?.generateMipmapsForTexture(&texture.raw);
        Ok(())
    }

    pub(crate) fn render_pass(
        &mut self,
        desc: &RenderPassDesc<'_>,
    ) -> Result<RenderPass<'_>, GpuError> {
        self.end_blit();
        let pass = MTLRenderPassDescriptor::new();
        for (index, attachment) in desc.color.iter().enumerate() {
            let texture = &attachment.texture.0;
            self.claim_texture(texture)?;
            // SAFETY: The pass has at most `max_color_attachments` color attachments.
            let color = unsafe { pass.colorAttachments().objectAtIndexedSubscript(index) };
            color.setTexture(Some(&texture.raw));
            match attachment.load {
                LoadOp::Clear([red, green, blue, alpha]) => {
                    color.setLoadAction(MTLLoadAction::Clear);
                    color.setClearColor(MTLClearColor {
                        red,
                        green,
                        blue,
                        alpha,
                    });
                }
                LoadOp::Load => color.setLoadAction(MTLLoadAction::Load),
                LoadOp::DontCare => color.setLoadAction(MTLLoadAction::DontCare),
            }
            let store = match (attachment.resolve, attachment.store) {
                (Some(resolve), store) => {
                    self.claim_texture(&resolve.0)?;
                    color.setResolveTexture(Some(&resolve.0.raw));
                    match store {
                        StoreOp::Store => MTLStoreAction::StoreAndMultisampleResolve,
                        StoreOp::Discard => MTLStoreAction::MultisampleResolve,
                    }
                }
                (None, StoreOp::Store) => MTLStoreAction::Store,
                (None, StoreOp::Discard) => MTLStoreAction::DontCare,
            };
            color.setStoreAction(store);
        }
        if let Some(depth_attachment) = &desc.depth {
            let texture = &depth_attachment.texture.0;
            self.claim_texture(texture)?;
            let depth = pass.depthAttachment();
            depth.setTexture(Some(&texture.raw));
            match depth_attachment.load {
                LoadOp::Clear(value) => {
                    depth.setLoadAction(MTLLoadAction::Clear);
                    depth.setClearDepth(value as f64);
                }
                LoadOp::Load => depth.setLoadAction(MTLLoadAction::Load),
                LoadOp::DontCare => depth.setLoadAction(MTLLoadAction::DontCare),
            }
            depth.setStoreAction(match depth_attachment.store {
                StoreOp::Store => MTLStoreAction::Store,
                StoreOp::Discard => MTLStoreAction::DontCare,
            });
        }
        let encoder = self
            .command_buffer
            .renderCommandEncoderWithDescriptor(&pass)
            .ok_or_else(backend_error("creating a render encoder"))?;
        let samples = desc
            .color
            .first()
            .map(|attachment| attachment.texture.sample_count())
            .or(desc.depth.map(|depth| depth.texture.sample_count()))
            .unwrap_or(1);
        Ok(RenderPass {
            encoder,
            queue: self.queue.clone(),
            pipeline: None,
            index_buffer: None,
            sizes: BufferSizeTable::default(),
            attachments: Attachments {
                colors: desc
                    .color
                    .iter()
                    .map(|attachment| attachment.texture.format())
                    .collect(),
                depth: desc.depth.map(|depth| depth.texture.format()),
                samples,
            },
            _frame: PhantomData,
        })
    }

    pub(crate) fn submit(mut self) -> Result<(), GpuError> {
        let reads = Cell::new(Some(std::mem::take(&mut self.reads)));
        let lost = self.lost.clone();
        let command_buffer = self.finish()?;
        let block = RcBlock::new(
            move |buffer: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                // SAFETY: Metal passes the command buffer that just completed.
                let status = command_status(unsafe { buffer.as_ref() });
                if let Err(error) = &status {
                    mark_lost(error, &lost);
                }
                for (read, completer) in reads.take().into_iter().flatten() {
                    completer.complete(status.clone().map(|()| read.data()));
                }
            },
        );
        // SAFETY: Metal copies the block and calls it once, on any thread, after the buffer
        // completes. Its captures are owned, and the completers and flag are thread-safe.
        unsafe {
            command_buffer.addCompletedHandler(RcBlock::as_ptr(&block));
        }
        command_buffer.commit();
        Ok(())
    }
}

pub(crate) struct RenderPass<'a> {
    encoder: Retained<ProtocolObject<dyn MTLRenderCommandEncoder>>,
    queue: MtlQueue,
    pipeline: Option<Rc<PipelineInner>>,
    attachments: Attachments,
    index_buffer: Option<IndexBinding>,
    sizes: BufferSizeTable,
    _frame: PhantomData<&'a mut ()>,
}

#[derive(Default)]
struct BufferSizeTable {
    slot: usize,
    bytes: Vec<u32>,
}

impl BufferSizeTable {
    fn new(shader: &ParsedShader) -> Self {
        shader.sizes.map_or_else(Self::default, |sizes| Self {
            slot: sizes.metal_slot as usize,
            bytes: vec![0; sizes.count as usize],
        })
    }

    fn record(&mut self, entry: &Binding, bytes: u64) {
        if let Some(index) = entry.size_index {
            self.bytes[index as usize] = bytes.min(u64::from(u32::MAX)) as u32;
        }
    }

    fn data(&self) -> Option<(NonNull<std::ffi::c_void>, usize)> {
        (!self.bytes.is_empty()).then(|| {
            (
                NonNull::from(self.bytes.as_slice()).cast(),
                self.bytes.len() * size_of::<u32>(),
            )
        })
    }
}

struct IndexBinding {
    buffer: MtlBuffer,
    offset: u64,
    format: IndexFormat,
    count: u64,
}

impl Drop for RenderPass<'_> {
    fn drop(&mut self) {
        self.encoder.endEncoding();
    }
}

impl RenderPass<'_> {
    fn shader(&self) -> Option<&ParsedShader> {
        self.pipeline.as_deref().map(|pipeline| &*pipeline.shader)
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: &RenderPipeline) -> Result<(), GpuError> {
        let inner = &pipeline.0;
        if inner.attachments != self.attachments {
            return Err(GpuError::InvalidArgument(
                "the pipeline's color targets, depth and sample count differ from the pass".into(),
            ));
        }
        self.encoder.setRenderPipelineState(&inner.state);
        if let Some(depth_state) = &inner.depth_state {
            self.encoder.setDepthStencilState(Some(depth_state));
        }
        self.encoder.setCullMode(inner.cull_mode);
        self.encoder.setFrontFacingWinding(inner.winding);
        self.sizes = BufferSizeTable::new(&inner.shader);
        self.pipeline = Some(inner.clone());
        Ok(())
    }

    pub(crate) fn set_vertex_buffer(
        &mut self,
        slot: u32,
        buffer: &Buffer,
        offset: u64,
    ) -> Result<(), GpuError> {
        let pipeline = self.pipeline.as_ref().ok_or_else(|| {
            GpuError::InvalidArgument("set a pipeline before binding vertex buffers".into())
        })?;
        if slot >= pipeline.vertex_buffers
            || !buffer.usage.contains(BufferUsage::VERTEX)
            || offset >= buffer.size
        {
            return Err(GpuError::InvalidArgument(format!(
                "vertex buffer slot {slot} or offset {offset} doesn't fit the pipeline and buffer"
            )));
        }
        claim(&buffer.last_queue, &self.queue)?;
        // SAFETY: The slot maps to a buffer index the pipeline's vertex descriptor declares,
        // and the offset lies within the buffer.
        unsafe {
            self.encoder.setVertexBuffer_offset_atIndex(
                Some(&buffer.raw),
                offset as usize,
                (VERTEX_BUFFER_TOP - slot) as usize,
            );
        }
        Ok(())
    }

    pub(crate) fn set_buffer(
        &mut self,
        binding: u32,
        buffer: &Buffer,
        offset: u64,
    ) -> Result<(), GpuError> {
        let entry = buffer_binding(self.shader(), binding, buffer, offset)?;
        claim(&buffer.last_queue, &self.queue)?;
        self.sizes.record(&entry, buffer.size - offset);
        let index = entry.metal_slot as usize;
        // SAFETY: The slot comes from the shader's binding table and the offset lies within
        // the buffer.
        unsafe {
            if entry.vertex {
                self.encoder.setVertexBuffer_offset_atIndex(
                    Some(&buffer.raw),
                    offset as usize,
                    index,
                );
            }
            if entry.fragment {
                self.encoder.setFragmentBuffer_offset_atIndex(
                    Some(&buffer.raw),
                    offset as usize,
                    index,
                );
            }
        }
        Ok(())
    }

    pub(crate) fn set_texture(&mut self, binding: u32, texture: &Texture) -> Result<(), GpuError> {
        let entry = texture_binding(self.shader(), binding, texture)?;
        claim(&texture.last_queue, &self.queue)?;
        let raw = texture.for_binding(&entry)?;
        let index = entry.metal_slot as usize;
        // SAFETY: The slot comes from the shader's binding table.
        unsafe {
            if entry.vertex {
                self.encoder.setVertexTexture_atIndex(Some(raw), index);
            }
            if entry.fragment {
                self.encoder.setFragmentTexture_atIndex(Some(raw), index);
            }
        }
        Ok(())
    }

    pub(crate) fn set_sampler(&mut self, binding: u32, sampler: &Sampler) -> Result<(), GpuError> {
        let entry = find_binding(self.shader(), binding, |kind| kind == BindingKind::Sampler)?;
        let index = entry.metal_slot as usize;
        // SAFETY: The slot comes from the shader's binding table.
        unsafe {
            if entry.vertex {
                self.encoder
                    .setVertexSamplerState_atIndex(Some(&sampler.raw), index);
            }
            if entry.fragment {
                self.encoder
                    .setFragmentSamplerState_atIndex(Some(&sampler.raw), index);
            }
        }
        Ok(())
    }

    pub(crate) fn set_viewport(&mut self, viewport: Viewport) {
        self.encoder.setViewport(MTLViewport {
            originX: viewport.x as f64,
            originY: viewport.y as f64,
            width: viewport.width as f64,
            height: viewport.height as f64,
            znear: viewport.min_depth as f64,
            zfar: viewport.max_depth as f64,
        });
    }

    pub(crate) fn set_index_buffer(
        &mut self,
        buffer: &Buffer,
        offset: u64,
        format: IndexFormat,
    ) -> Result<(), GpuError> {
        if !buffer.usage.contains(BufferUsage::INDEX) {
            return Err(GpuError::InvalidArgument(
                "index buffers need BufferUsage::INDEX".into(),
            ));
        }
        claim(&buffer.last_queue, &self.queue)?;
        self.index_buffer = Some(IndexBinding {
            buffer: buffer.raw.clone(),
            offset,
            format,
            count: (buffer.size - offset) / format.size(),
        });
        Ok(())
    }

    fn push_sizes(&self) {
        if let Some((bytes, length)) = self.sizes.data() {
            // SAFETY: Metal copies `length` bytes of the live table before returning.
            unsafe {
                self.encoder
                    .setVertexBytes_length_atIndex(bytes, length, self.sizes.slot);
                self.encoder
                    .setFragmentBytes_length_atIndex(bytes, length, self.sizes.slot);
            }
        }
    }

    pub(crate) fn draw_indexed(
        &mut self,
        indices: Range<u32>,
        base_vertex: i32,
    ) -> Result<(), GpuError> {
        self.push_sizes();
        let pipeline = self
            .pipeline
            .as_ref()
            .ok_or_else(|| GpuError::InvalidArgument("set a pipeline before drawing".into()))?;
        let index = self.index_buffer.as_ref().ok_or_else(|| {
            GpuError::InvalidArgument("set an index buffer before an indexed draw".into())
        })?;
        if u64::from(indices.end) > index.count {
            return Err(GpuError::InvalidArgument(format!(
                "indices {indices:?} run past the {} in the index buffer",
                index.count
            )));
        }
        let index_type = match index.format {
            IndexFormat::Uint16 => MTLIndexType::UInt16,
            IndexFormat::Uint32 => MTLIndexType::UInt32,
        };
        // SAFETY: The index range lies within the bound buffer, whose offset is 4-byte aligned;
        // Metal validates vertex reads against bound lengths.
        unsafe {
            self.encoder
                .drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset_instanceCount_baseVertex_baseInstance(
                    pipeline.primitive,
                    indices.len(),
                    index_type,
                    &index.buffer,
                    (index.offset + u64::from(indices.start) * index.format.size()) as usize,
                    1,
                    base_vertex as isize,
                    0,
                );
        }
        Ok(())
    }

    pub(crate) fn draw(&mut self, vertices: Range<u32>) -> Result<(), GpuError> {
        self.push_sizes();
        let pipeline = self
            .pipeline
            .as_ref()
            .ok_or_else(|| GpuError::InvalidArgument("set a pipeline before drawing".into()))?;
        // SAFETY: The pipeline is set; Metal validates buffer reads against bound lengths.
        unsafe {
            self.encoder.drawPrimitives_vertexStart_vertexCount(
                pipeline.primitive,
                vertices.start as usize,
                vertices.len(),
            );
        }
        Ok(())
    }
}

pub(crate) struct ComputePass<'a> {
    encoder: Retained<ProtocolObject<dyn MTLComputeCommandEncoder>>,
    queue: MtlQueue,
    pipeline: Option<Rc<ComputeInner>>,
    sizes: BufferSizeTable,
    _frame: PhantomData<&'a mut ()>,
}

impl Drop for ComputePass<'_> {
    fn drop(&mut self) {
        self.encoder.endEncoding();
    }
}

impl ComputePass<'_> {
    fn shader(&self) -> Option<&ParsedShader> {
        self.pipeline.as_deref().map(|pipeline| &*pipeline.shader)
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: &ComputePipeline) -> Result<(), GpuError> {
        self.encoder.setComputePipelineState(&pipeline.0.state);
        for (index, length) in pipeline.0.workgroup_memory.iter().enumerate() {
            // SAFETY: The lengths are multiples of 16 within the device limit, in the order the
            // translated kernel declares its threadgroup arguments.
            unsafe {
                self.encoder
                    .setThreadgroupMemoryLength_atIndex(*length as usize, index);
            }
        }
        self.sizes = BufferSizeTable::new(&pipeline.0.shader);
        self.pipeline = Some(pipeline.0.clone());
        Ok(())
    }

    pub(crate) fn set_buffer(
        &mut self,
        binding: u32,
        buffer: &Buffer,
        offset: u64,
    ) -> Result<(), GpuError> {
        let entry = buffer_binding(self.shader(), binding, buffer, offset)?;
        claim(&buffer.last_queue, &self.queue)?;
        self.sizes.record(&entry, buffer.size - offset);
        if entry.compute {
            // SAFETY: The slot comes from the shader's binding table and the offset lies within
            // the buffer.
            unsafe {
                self.encoder.setBuffer_offset_atIndex(
                    Some(&buffer.raw),
                    offset as usize,
                    entry.metal_slot as usize,
                );
            }
        }
        Ok(())
    }

    pub(crate) fn set_texture(&mut self, binding: u32, texture: &Texture) -> Result<(), GpuError> {
        let entry = texture_binding(self.shader(), binding, texture)?;
        claim(&texture.last_queue, &self.queue)?;
        if entry.compute {
            let raw = texture.for_binding(&entry)?;
            // SAFETY: The slot comes from the shader's binding table.
            unsafe {
                self.encoder
                    .setTexture_atIndex(Some(raw), entry.metal_slot as usize);
            }
        }
        Ok(())
    }

    pub(crate) fn set_sampler(&mut self, binding: u32, sampler: &Sampler) -> Result<(), GpuError> {
        let entry = find_binding(self.shader(), binding, |kind| kind == BindingKind::Sampler)?;
        if entry.compute {
            // SAFETY: The slot comes from the shader's binding table.
            unsafe {
                self.encoder
                    .setSamplerState_atIndex(Some(&sampler.raw), entry.metal_slot as usize);
            }
        }
        Ok(())
    }

    pub(crate) fn dispatch(&mut self, groups: [u32; 3]) -> Result<(), GpuError> {
        let pipeline = self
            .pipeline
            .as_ref()
            .ok_or_else(|| GpuError::InvalidArgument("set a pipeline before dispatching".into()))?;
        if let Some((bytes, length)) = self.sizes.data() {
            // SAFETY: Metal copies `length` bytes of the live table before returning.
            unsafe {
                self.encoder
                    .setBytes_length_atIndex(bytes, length, self.sizes.slot);
            }
        }
        let size = |[width, height, depth]: [u32; 3]| MTLSize {
            width: width as usize,
            height: height as usize,
            depth: depth as usize,
        };
        self.encoder
            .dispatchThreadgroups_threadsPerThreadgroup(size(groups), size(pipeline.workgroup));
        Ok(())
    }
}

fn origin(region: TextureRegion) -> MTLOrigin {
    MTLOrigin {
        x: region.x as usize,
        y: region.y as usize,
        z: 0,
    }
}

fn size(region: TextureRegion) -> MTLSize {
    MTLSize {
        width: region.width as usize,
        height: region.height as usize,
        depth: 1,
    }
}

fn pixel_format(format: TextureFormat) -> MTLPixelFormat {
    match format {
        TextureFormat::Rgba8Unorm => MTLPixelFormat::RGBA8Unorm,
        TextureFormat::Bgra8Unorm => MTLPixelFormat::BGRA8Unorm,
        TextureFormat::R32Float => MTLPixelFormat::R32Float,
        TextureFormat::Rgba16Float => MTLPixelFormat::RGBA16Float,
        TextureFormat::Rgba32Float => MTLPixelFormat::RGBA32Float,
        TextureFormat::Depth32Float => MTLPixelFormat::Depth32Float,
    }
}

fn vertex_format(format: VertexFormat) -> MTLVertexFormat {
    match format {
        VertexFormat::Float32 => MTLVertexFormat::Float,
        VertexFormat::Float32x2 => MTLVertexFormat::Float2,
        VertexFormat::Float32x3 => MTLVertexFormat::Float3,
        VertexFormat::Float32x4 => MTLVertexFormat::Float4,
        VertexFormat::Uint32 => MTLVertexFormat::UInt,
    }
}

fn blend_factor(factor: BlendFactor) -> MTLBlendFactor {
    match factor {
        BlendFactor::Zero => MTLBlendFactor::Zero,
        BlendFactor::One => MTLBlendFactor::One,
        BlendFactor::SrcAlpha => MTLBlendFactor::SourceAlpha,
        BlendFactor::OneMinusSrcAlpha => MTLBlendFactor::OneMinusSourceAlpha,
        BlendFactor::DstAlpha => MTLBlendFactor::DestinationAlpha,
        BlendFactor::OneMinusDstAlpha => MTLBlendFactor::OneMinusDestinationAlpha,
    }
}

fn blend_op(op: BlendOp) -> MTLBlendOperation {
    match op {
        BlendOp::Add => MTLBlendOperation::Add,
        BlendOp::Subtract => MTLBlendOperation::Subtract,
        BlendOp::Max => MTLBlendOperation::Max,
    }
}

fn compare_function(compare: CompareFunction) -> MTLCompareFunction {
    match compare {
        CompareFunction::Always => MTLCompareFunction::Always,
        CompareFunction::Less => MTLCompareFunction::Less,
        CompareFunction::LessEqual => MTLCompareFunction::LessEqual,
        CompareFunction::Greater => MTLCompareFunction::Greater,
        CompareFunction::GreaterEqual => MTLCompareFunction::GreaterEqual,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Extent, TextureDesc};
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };

    fn device() -> Device {
        let device = objc2_metal::MTLCreateSystemDefaultDevice().expect("a Metal device");
        let queue = device.newCommandQueue().expect("a command queue");
        Device::from_raw(device, queue).unwrap()
    }

    fn pooled(device: &Device) -> Vec<(usize, usize)> {
        device
            .0
            .staging
            .lock()
            .free
            .iter()
            .map(|buffer| (buffer.length(), ptr::from_ref(&**buffer).addr()))
            .collect()
    }

    fn wait(future: ReadFuture) -> Result<TextureData, GpuError> {
        let mut future = pin!(future);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(result) = future.as_mut().poll(&mut cx) {
                return result;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn reads_reuse_staging_buffers() {
        let device = device();
        let texture = device
            .create_texture(&TextureDesc::new(
                Extent::new(64, 64),
                TextureFormat::Rgba8Unorm,
                TextureUsage::SAMPLED,
            ))
            .unwrap();
        let region = TextureRegion {
            width: 64,
            height: 64,
            ..Default::default()
        };

        device.read_texture_blocking(&texture, region).unwrap();
        let first = pooled(&device);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].0, MIN_STAGING_BYTES);
        wait(device.read_texture(&texture, region)).unwrap();
        assert_eq!(pooled(&device), first);

        let mut frame = device.begin_default_frame().unwrap();
        let dropped = frame.read_texture(&texture, region);
        assert!(pooled(&device).is_empty());
        drop(frame);
        assert!(matches!(wait(dropped), Err(GpuError::Dropped)));
        assert_eq!(pooled(&device), first);

        let canceled = device.read_texture(&texture, region);
        drop(canceled);
        let start = std::time::Instant::now();
        while pooled(&device).is_empty() {
            assert!(
                start.elapsed().as_secs() < 5,
                "the canceled read kept its buffer"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(pooled(&device), first);

        let large = device
            .create_texture(&TextureDesc::new(
                Extent::new(512, 512),
                TextureFormat::Rgba8Unorm,
                TextureUsage::SAMPLED,
            ))
            .unwrap();
        device
            .read_texture_blocking(
                &large,
                TextureRegion {
                    width: 512,
                    height: 512,
                    ..Default::default()
                },
            )
            .unwrap();
        let lengths: Vec<_> = pooled(&device).iter().map(|(length, _)| *length).collect();
        assert_eq!(lengths, [MIN_STAGING_BYTES, 1 << 20]);
    }

    #[test]
    fn a_lost_device_changes_generation_and_refuses_work() {
        let device = device();
        assert_eq!(device.generation(), 0);
        device.0.lost.store(true, Ordering::Relaxed);
        assert_eq!(device.generation(), 1);
        assert!(matches!(
            device.begin_default_frame(),
            Err(GpuError::DeviceLost)
        ));
    }

    #[test]
    fn the_pool_keeps_at_most_its_budget() {
        let staging = Staging::default();
        let device = objc2_metal::MTLCreateSystemDefaultDevice().unwrap();
        let held: Vec<_> = (0..5)
            .map(|_| staging.take(&device, STAGING_POOL_BYTES / 4).unwrap())
            .collect();
        drop(held);
        let pool = staging.lock();
        assert_eq!(pool.free.len(), 4);
        assert_eq!(pool.bytes, STAGING_POOL_BYTES);
    }
}
