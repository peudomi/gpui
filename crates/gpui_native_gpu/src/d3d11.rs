use crate::{
    AddressMode, BlendFactor, BlendOp, BufferDesc, BufferUsage, Capabilities, CompareFunction,
    ComputePipelineDesc, CullMode, FilterMode, FrontFace, GpuError, IndexFormat, Limits, LoadOp,
    ReadFuture, RenderPassDesc, RenderPipelineDesc, SamplerDesc, ShaderSource, TextureData,
    TextureDesc, TextureFormat, TextureRegion, TextureUsage, Topology, VertexFormat, Viewport,
    read::ReadCompleter,
    shader::{Binding, BindingKind, ParsedShader, SPECIAL_CONSTANTS_REGISTER},
    types::{MAX_COLOR_ATTACHMENTS, MAX_DISPATCH_GROUPS, TextureInfo},
};
use std::{
    borrow::Cow,
    cell::{Cell, OnceCell, RefCell},
    collections::{HashMap, VecDeque},
    ffi::c_void,
    ops::Range,
    ptr,
    rc::Rc,
    sync::{Mutex, OnceLock, mpsc},
    task::Waker,
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::S_OK,
        Graphics::{
            Direct3D::{
                D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY,
                D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
                D3D11_SRV_DIMENSION_BUFFEREX, D3D11_SRV_DIMENSION_TEXTURE2D,
                D3D11_SRV_DIMENSION_TEXTURE2DARRAY,
            },
            Direct3D11::*,
            Dxgi::Common::{
                DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_D32_FLOAT,
                DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R16G16B16A16_FLOAT,
                DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32_UINT,
                DXGI_FORMAT_R32G32_FLOAT, DXGI_FORMAT_R32G32B32_FLOAT,
                DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_SAMPLE_DESC,
            },
            Dxgi::{DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET},
        },
    },
    core::{Interface, PCSTR},
};

const UNIFORM_OFFSET_ALIGNMENT: u64 = 256;
const RAW_VIEW_ALIGNMENT: u64 = 16;
const MAX_CONSTANT_BUFFER_BYTES: u64 = 65536;
const MAX_WORKGROUP_MEMORY: u64 = 32768;
const MIN_STAGING_SIDE: u32 = 16;
const STAGING_POOL_BYTES: usize = 64 << 20;
const READ_POLL_INTERVAL: Duration = Duration::from_millis(1);

fn backend_error(context: &str) -> impl FnOnce(windows::core::Error) -> GpuError + '_ {
    move |error| api_error(context, error)
}

fn api_error(context: &str, error: windows::core::Error) -> GpuError {
    let code = error.code();
    if code == DXGI_ERROR_DEVICE_REMOVED
        || code == DXGI_ERROR_DEVICE_RESET
        || code == DXGI_ERROR_DEVICE_HUNG
    {
        GpuError::DeviceLost
    } else {
        GpuError::Backend(format!("Direct3D 11: {context} failed: {error}"))
    }
}

fn missing(context: &str) -> GpuError {
    GpuError::Backend(format!("Direct3D 11: {context} returned nothing"))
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
    let alignment = match entry.kind {
        BindingKind::Uniform => UNIFORM_OFFSET_ALIGNMENT,
        _ => RAW_VIEW_ALIGNMENT,
    };
    if !offset.is_multiple_of(alignment) {
        return Err(GpuError::InvalidArgument(format!(
            "{usage:?} offsets are multiples of {alignment}"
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

fn dxgi_format(format: TextureFormat) -> DXGI_FORMAT {
    match format {
        TextureFormat::Rgba8Unorm => DXGI_FORMAT_R8G8B8A8_UNORM,
        TextureFormat::Bgra8Unorm => DXGI_FORMAT_B8G8R8A8_UNORM,
        TextureFormat::R32Float => DXGI_FORMAT_R32_FLOAT,
        TextureFormat::Rgba16Float => DXGI_FORMAT_R16G16B16A16_FLOAT,
        TextureFormat::Rgba32Float => DXGI_FORMAT_R32G32B32A32_FLOAT,
        TextureFormat::Depth32Float => DXGI_FORMAT_D32_FLOAT,
    }
}

fn subresource(texture: &Texture, mip: u32, layer: u32) -> u32 {
    mip + layer * texture.desc.mip_levels
}

fn region_box(region: TextureRegion) -> D3D11_BOX {
    D3D11_BOX {
        left: region.x,
        top: region.y,
        front: 0,
        right: region.x + region.width,
        bottom: region.y + region.height,
        back: 1,
    }
}

#[derive(PartialEq)]
enum QueryState {
    Pending,
    Done,
}

fn query_state(
    context: &ID3D11DeviceContext,
    query: &ID3D11Query,
    flush: bool,
) -> Result<QueryState, GpuError> {
    let mut done = 0u32;
    let flags = if flush {
        0
    } else {
        D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32
    };
    // SAFETY: An event query writes a 32-bit BOOL. The `windows` wrapper maps `S_FALSE` (not
    // done yet) to `Ok`, so this calls through the vtable to tell the two apart.
    let result = unsafe {
        (Interface::vtable(context).GetData)(
            Interface::as_raw(context),
            query.as_raw(),
            (&raw mut done).cast(),
            size_of::<u32>() as u32,
            flags,
        )
    };
    result
        .ok()
        .map_err(backend_error("waiting for submitted work"))?;
    Ok(if result == S_OK && done != 0 {
        QueryState::Done
    } else {
        QueryState::Pending
    })
}

struct StagingPool {
    free: VecDeque<(StagingKey, ID3D11Texture2D)>,
    bytes: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct StagingKey {
    format: TextureFormat,
    width: u32,
    height: u32,
}

impl StagingKey {
    fn bytes(self) -> usize {
        self.width as usize * self.height as usize * self.format.bytes_per_texel()
    }
}

#[derive(Clone)]
struct Staging(Rc<RefCell<StagingPool>>);

impl Staging {
    fn new() -> Self {
        Self(Rc::new(RefCell::new(StagingPool {
            free: VecDeque::new(),
            bytes: 0,
        })))
    }

    fn take(
        &self,
        device: &ID3D11Device,
        format: TextureFormat,
        width: u32,
        height: u32,
    ) -> Result<StagingTexture, GpuError> {
        let key = if format.is_depth() {
            StagingKey {
                format,
                width,
                height,
            }
        } else {
            let side = |extent: u32| extent.next_power_of_two().max(MIN_STAGING_SIDE);
            StagingKey {
                format,
                width: side(width),
                height: side(height),
            }
        };
        let reused = {
            let mut pool = self.0.borrow_mut();
            let found = pool.free.iter().position(|(free, _)| *free == key);
            found
                .and_then(|index| pool.free.remove(index))
                .map(|(key, texture)| {
                    pool.bytes -= key.bytes();
                    texture
                })
        };
        let texture = match reused {
            Some(texture) => texture,
            None => {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: key.width,
                    Height: key.height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: dxgi_format(format),
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut texture = None;
                // SAFETY: The description is valid and `texture` is a valid out pointer.
                unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
                    .map_err(backend_error("creating a read texture"))?;
                texture.ok_or_else(|| missing("creating a read texture"))?
            }
        };
        Ok(StagingTexture {
            texture: Some(texture),
            key,
            pool: self.clone(),
        })
    }

    fn give_back(&self, key: StagingKey, texture: ID3D11Texture2D) {
        let bytes = key.bytes();
        if bytes > STAGING_POOL_BYTES {
            return;
        }
        let mut pool = self.0.borrow_mut();
        while pool.bytes + bytes > STAGING_POOL_BYTES {
            let Some((oldest, _)) = pool.free.pop_front() else {
                break;
            };
            pool.bytes -= oldest.bytes();
        }
        pool.bytes += bytes;
        pool.free.push_back((key, texture));
    }
}

struct StagingTexture {
    texture: Option<ID3D11Texture2D>,
    key: StagingKey,
    pool: Staging,
}

impl StagingTexture {
    fn raw(&self) -> &ID3D11Texture2D {
        self.texture.as_ref().expect("held until dropped")
    }
}

impl Drop for StagingTexture {
    fn drop(&mut self) {
        if let Some(texture) = self.texture.take() {
            self.pool.give_back(self.key, texture);
        }
    }
}

struct PendingRead {
    staging: StagingTexture,
    width: u32,
    height: u32,
    format: TextureFormat,
}

impl PendingRead {
    fn data(&self, context: &ID3D11DeviceContext) -> Result<TextureData, GpuError> {
        let staging = self.staging.raw();
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: The staging texture allows CPU reads and is unmapped below.
        unsafe { context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
            .map_err(backend_error("mapping a read texture"))?;
        let row = self.width as usize * self.format.bytes_per_texel();
        let mut bytes = Vec::with_capacity(row * self.height as usize);
        // SAFETY: The mapping holds `height` rows `RowPitch` bytes apart, each at least `row`
        // bytes long, until `Unmap`.
        unsafe {
            for y in 0..self.height as usize {
                let line = mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize);
                bytes.extend_from_slice(std::slice::from_raw_parts(line, row));
            }
            context.Unmap(staging, 0);
        }
        Ok(TextureData {
            width: self.width,
            height: self.height,
            format: self.format,
            bytes,
        })
    }
}

struct Submitted {
    context: ID3D11DeviceContext,
    query: ID3D11Query,
    reads: Vec<(PendingRead, ReadCompleter)>,
    lost: Rc<Cell<bool>>,
}

thread_local! {
    static SUBMITTED: RefCell<Vec<Submitted>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn poll_reads() {
    let finished: Vec<(Submitted, Result<(), GpuError>)> = SUBMITTED.with(|submitted| {
        let mut submitted = submitted.borrow_mut();
        let mut finished = Vec::new();
        let mut index = 0;
        while index < submitted.len() {
            let entry = &submitted[index];
            match query_state(&entry.context, &entry.query, false) {
                Ok(QueryState::Pending) => index += 1,
                Ok(QueryState::Done) => finished.push((submitted.swap_remove(index), Ok(()))),
                Err(error) => finished.push((submitted.swap_remove(index), Err(error))),
            }
        }
        finished
    });
    for (entry, status) in finished {
        for (read, completer) in entry.reads {
            let result = status
                .clone()
                .and_then(|()| read.data(&entry.context))
                .inspect_err(|error| {
                    if matches!(error, GpuError::DeviceLost) {
                        entry.lost.set(true);
                    }
                });
            completer.complete(result);
        }
    }
}

pub(crate) fn wake_later(waker: &Waker) {
    if SUBMITTED.with(|submitted| submitted.borrow().is_empty()) {
        return;
    }
    static TIMER: OnceLock<Mutex<mpsc::Sender<Waker>>> = OnceLock::new();
    let sender = TIMER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<Waker>();
        std::thread::Builder::new()
            .name("gpui_native_gpu reads".into())
            .spawn(move || {
                while let Ok(waker) = receiver.recv() {
                    std::thread::sleep(READ_POLL_INTERVAL);
                    waker.wake();
                    for waker in receiver.try_iter() {
                        waker.wake();
                    }
                }
            })
            .expect("spawning the read timer thread");
        Mutex::new(sender)
    });
    sender
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .send(waker.clone())
        .ok();
}

struct DeviceInner {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    compute: bool,
    typed_uav_loads: Vec<TextureFormat>,
    driver_command_lists: bool,
    max_texture_dimension: u32,
    max_array_layers: u32,
    special_constants: ID3D11Buffer,
    staging: Staging,
    lost: Rc<Cell<bool>>,
}

#[derive(Clone)]
pub(crate) struct Device(Rc<DeviceInner>);

impl Device {
    #[cfg(feature = "gpui")]
    pub(crate) fn for_window(window: &gpui::Window) -> Result<Self, GpuError> {
        match window.gpu_context() {
            Some(gpui::GpuContext::Direct3D11 { device }) => Self::from_raw(device),
            _ => Err(GpuError::NoContext),
        }
    }

    pub(crate) fn from_raw(device: ID3D11Device) -> Result<Self, GpuError> {
        // SAFETY: Every Direct3D 11 device has an immediate context and a feature level.
        let (context, feature_level) = unsafe {
            (
                device
                    .GetImmediateContext()
                    .map_err(backend_error("getting the immediate context"))?,
                device.GetFeatureLevel(),
            )
        };
        let level_11 = feature_level.0 >= D3D_FEATURE_LEVEL_11_0.0;
        let mut threading = D3D11_FEATURE_DATA_THREADING::default();
        // SAFETY: `threading` is the structure this feature query fills.
        unsafe {
            device.CheckFeatureSupport(
                D3D11_FEATURE_THREADING,
                (&raw mut threading).cast(),
                size_of::<D3D11_FEATURE_DATA_THREADING>() as u32,
            )
        }
        .map_err(backend_error("querying threading support"))?;
        let typed_uav_loads = typed_uav_load_formats(&device);
        let special_constants = create_raw_buffer(
            &device,
            &D3D11_BUFFER_DESC {
                ByteWidth: 16,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            },
            None,
        )?;
        Ok(Self(Rc::new(DeviceInner {
            device,
            context,
            compute: level_11,
            typed_uav_loads,
            driver_command_lists: threading.DriverCommandLists.as_bool(),
            max_texture_dimension: if level_11 { 16384 } else { 8192 },
            max_array_layers: if level_11 { 2048 } else { 512 },
            special_constants,
            staging: Staging::new(),
            lost: Rc::default(),
        })))
    }

    pub(crate) fn limits(&self) -> Limits {
        Limits {
            max_texture_dimension_2d: self.0.max_texture_dimension,
            max_texture_array_layers: self.0.max_array_layers,
            uniform_offset_alignment: UNIFORM_OFFSET_ALIGNMENT,
            max_color_attachments: MAX_COLOR_ATTACHMENTS,
            max_dispatch_groups: MAX_DISPATCH_GROUPS,
        }
    }

    pub(crate) fn capabilities(&self) -> Capabilities {
        Capabilities {
            compute: self.0.compute,
            transient_attachments: false,
            read_write_storage_textures: [
                TextureFormat::Rgba8Unorm,
                TextureFormat::Rgba16Float,
                TextureFormat::Rgba32Float,
            ]
            .iter()
            .all(|format| self.0.typed_uav_loads.contains(format)),
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        u64::from(self.check_lost().is_err())
    }

    fn check_lost(&self) -> Result<(), GpuError> {
        // SAFETY: Querying the removal reason has no preconditions.
        if self.0.lost.get() || unsafe { self.0.device.GetDeviceRemovedReason() }.is_err() {
            self.0.lost.set(true);
            return Err(GpuError::DeviceLost);
        }
        Ok(())
    }

    fn frame(&self) -> Result<Frame<'_>, GpuError> {
        poll_reads();
        self.check_lost()?;
        let mut context = None;
        // SAFETY: `context` is a valid out pointer.
        unsafe { self.0.device.CreateDeferredContext(0, Some(&mut context)) }
            .map_err(backend_error("creating a deferred context"))?;
        let context = context.ok_or_else(|| missing("creating a deferred context"))?;
        Ok(Frame {
            device: self,
            context: Some(context),
            reads: Vec::new(),
        })
    }

    pub(crate) fn create_texture(&self, desc: &TextureDesc<'_>) -> Result<Texture, GpuError> {
        let depth = desc.format.is_depth();
        let mut bind = 0;
        if desc.usage.contains(TextureUsage::SAMPLED) && !depth {
            bind |= D3D11_BIND_SHADER_RESOURCE.0;
        }
        if desc.usage.contains(TextureUsage::RENDER_TARGET) {
            bind |= if depth {
                D3D11_BIND_DEPTH_STENCIL.0
            } else {
                D3D11_BIND_RENDER_TARGET.0
            };
        }
        if desc.usage.contains(TextureUsage::STORAGE) {
            bind |= D3D11_BIND_UNORDERED_ACCESS.0;
        }
        let generates_mips = desc.mip_levels > 1
            && !depth
            && desc
                .usage
                .contains(TextureUsage::RENDER_TARGET | TextureUsage::SAMPLED);
        let format = dxgi_format(desc.format);
        if desc.sample_count > 1 {
            // SAFETY: Querying multisample support has no preconditions.
            let levels = unsafe {
                self.0
                    .device
                    .CheckMultisampleQualityLevels(format, desc.sample_count)
            }
            .unwrap_or(0);
            if levels == 0 {
                return Err(GpuError::Unsupported("this multisampled format"));
            }
        }
        let raw_desc = D3D11_TEXTURE2D_DESC {
            Width: desc.size.width,
            Height: desc.size.height,
            MipLevels: desc.mip_levels,
            ArraySize: desc.array_layers,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: desc.sample_count,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind as u32,
            CPUAccessFlags: 0,
            MiscFlags: if generates_mips {
                D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32
            } else {
                0
            },
        };
        let mut raw = None;
        // SAFETY: `TextureDesc::validate` bounded every dimension, count and level by the limits.
        unsafe {
            self.0
                .device
                .CreateTexture2D(&raw_desc, None, Some(&mut raw))
        }
        .map_err(backend_error("creating a texture"))?;
        let raw = raw.ok_or_else(|| missing("creating a texture"))?;
        if let Some(label) = desc.label {
            set_name(&raw, label);
        }
        Ok(Texture {
            raw,
            desc: TextureInfo::from(desc),
            format,
            views: TextureViews::default(),
        })
    }

    pub(crate) fn create_buffer(
        &self,
        desc: &BufferDesc<'_>,
        contents: Option<&[u8]>,
    ) -> Result<Buffer, GpuError> {
        let width = desc.size.next_multiple_of(16);
        let width = u32::try_from(width)
            .map_err(|_| GpuError::InvalidArgument(format!("a {}-byte buffer", desc.size)))?;
        let mut bind = 0;
        if desc.usage.contains(BufferUsage::VERTEX) {
            bind |= D3D11_BIND_VERTEX_BUFFER.0;
        }
        if desc.usage.contains(BufferUsage::INDEX) {
            bind |= D3D11_BIND_INDEX_BUFFER.0;
        }
        let storage = desc.usage.contains(BufferUsage::STORAGE);
        if storage {
            bind |= D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_UNORDERED_ACCESS.0;
        }
        let mut initial = vec![0u8; width as usize];
        if let Some(contents) = contents {
            initial[..contents.len()].copy_from_slice(contents);
        }
        let raw = create_raw_buffer(
            &self.0.device,
            &D3D11_BUFFER_DESC {
                ByteWidth: width,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: bind as u32,
                CPUAccessFlags: 0,
                MiscFlags: if storage {
                    D3D11_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS.0 as u32
                } else {
                    0
                },
                StructureByteStride: 0,
            },
            Some(&initial),
        )?;
        if let Some(label) = desc.label {
            set_name(&raw, label);
        }
        Ok(Buffer {
            raw,
            size: desc.size,
            usage: desc.usage,
            views: RefCell::default(),
        })
    }

    pub(crate) fn create_sampler(&self, desc: &SamplerDesc) -> Result<Sampler, GpuError> {
        let linear = |mode| i32::from(mode == FilterMode::Linear);
        let filter = (linear(desc.min_filter) << 4)
            | (linear(desc.mag_filter) << 2)
            | linear(desc.mip_filter.unwrap_or(FilterMode::Nearest));
        let address = match desc.address_mode {
            AddressMode::ClampToEdge => D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressMode::Repeat => D3D11_TEXTURE_ADDRESS_WRAP,
        };
        let raw_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER(filter),
            AddressU: address,
            AddressV: address,
            AddressW: address,
            MipLODBias: 0.,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            BorderColor: [0.; 4],
            MinLOD: 0.,
            MaxLOD: if desc.mip_filter.is_some() {
                D3D11_FLOAT32_MAX
            } else {
                0.
            },
        };
        let mut raw = None;
        // SAFETY: The description is valid and `raw` is a valid out pointer.
        unsafe { self.0.device.CreateSamplerState(&raw_desc, Some(&mut raw)) }
            .map_err(backend_error("creating a sampler"))?;
        Ok(Sampler {
            raw: raw.ok_or_else(|| missing("creating a sampler"))?,
        })
    }

    pub(crate) fn create_shader(&self, source: &ShaderSource) -> Result<Shader, GpuError> {
        let shader_error = |message: String| GpuError::Shader {
            name: source.name.to_string(),
            message,
        };
        let parsed = ParsedShader::new(source.name, source.wgsl).map_err(shader_error)?;
        let supported = |format: TextureFormat| {
            format == TextureFormat::R32Float || self.0.typed_uav_loads.contains(&format)
        };
        if !parsed.read_write_storage_formats().all(supported) {
            return Err(GpuError::Unsupported("read-write storage textures"));
        }
        let entries = if source.binaries.is_empty() {
            compile_at_runtime(source.name, &parsed).map_err(shader_error)?
        } else {
            source
                .binaries
                .iter()
                .map(|(entry, code)| (entry.to_string(), Cow::Borrowed(*code)))
                .collect()
        };
        Ok(Shader {
            name: source.name.to_string(),
            parsed: Rc::new(parsed),
            entries,
        })
    }

    pub(crate) fn create_render_pipeline(
        &self,
        desc: &RenderPipelineDesc<'_>,
    ) -> Result<RenderPipeline, GpuError> {
        let shader = &desc.shader.0;
        let device = &self.0.device;
        let vertex_code = shader.code(desc.vertex_entry, naga::ShaderStage::Vertex)?;
        let fragment_code = shader.code(desc.fragment_entry, naga::ShaderStage::Fragment)?;
        let mut vertex = None;
        let mut fragment = None;
        // SAFETY: The code is DXBC compiled for these stages from the shader's HLSL.
        unsafe {
            device
                .CreateVertexShader(vertex_code, None, Some(&mut vertex))
                .map_err(backend_error("creating a vertex shader"))?;
            device
                .CreatePixelShader(fragment_code, None, Some(&mut fragment))
                .map_err(backend_error("creating a pixel shader"))?;
        }

        let mut elements = Vec::new();
        for (slot, layout) in desc.vertex_buffers.iter().enumerate() {
            for attribute in layout.attributes {
                if attribute.location >= D3D11_IA_VERTEX_INPUT_STRUCTURE_ELEMENT_COUNT {
                    return Err(GpuError::InvalidArgument(format!(
                        "vertex location {} is above {}",
                        attribute.location,
                        D3D11_IA_VERTEX_INPUT_STRUCTURE_ELEMENT_COUNT - 1
                    )));
                }
                elements.push(D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(c"LOC".as_ptr().cast()),
                    SemanticIndex: attribute.location,
                    Format: vertex_format(attribute.format),
                    InputSlot: slot as u32,
                    AlignedByteOffset: attribute.offset,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                });
            }
        }
        let layout = if elements.is_empty() {
            None
        } else {
            let mut layout = None;
            // SAFETY: The elements' semantic names are static C strings and the code is the
            // vertex shader the layout feeds.
            unsafe { device.CreateInputLayout(&elements, vertex_code, Some(&mut layout)) }
                .map_err(|error| GpuError::Shader {
                    name: shader.name.clone(),
                    message: format!(
                        "the vertex layout doesn't match {}: {error}",
                        desc.vertex_entry
                    ),
                })?;
            layout
        };

        let samples = desc.sample_count.max(1);
        let rasterizer_desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: match desc.cull_mode {
                CullMode::None => D3D11_CULL_NONE,
                CullMode::Front => D3D11_CULL_FRONT,
                CullMode::Back => D3D11_CULL_BACK,
            },
            FrontCounterClockwise: (desc.front_face == FrontFace::Ccw).into(),
            DepthBias: 0,
            DepthBiasClamp: 0.,
            SlopeScaledDepthBias: 0.,
            DepthClipEnable: true.into(),
            ScissorEnable: false.into(),
            MultisampleEnable: (samples > 1).into(),
            AntialiasedLineEnable: false.into(),
        };
        let mut rasterizer = None;
        // SAFETY: The description is valid and `rasterizer` is a valid out pointer.
        unsafe { device.CreateRasterizerState(&rasterizer_desc, Some(&mut rasterizer)) }
            .map_err(backend_error("creating a rasterizer state"))?;

        let mut blend_desc = D3D11_BLEND_DESC {
            AlphaToCoverageEnable: false.into(),
            IndependentBlendEnable: true.into(),
            ..Default::default()
        };
        for (target, raw) in desc.color_targets.iter().zip(&mut blend_desc.RenderTarget) {
            raw.RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
            if let Some(blend) = target.blend {
                raw.BlendEnable = true.into();
                raw.SrcBlend = blend_factor(blend.color.src);
                raw.DestBlend = blend_factor(blend.color.dst);
                raw.BlendOp = blend_op(blend.color.op);
                raw.SrcBlendAlpha = blend_factor(blend.alpha.src);
                raw.DestBlendAlpha = blend_factor(blend.alpha.dst);
                raw.BlendOpAlpha = blend_op(blend.alpha.op);
            }
        }
        let mut blend = None;
        // SAFETY: The description is valid and `blend` is a valid out pointer.
        unsafe { device.CreateBlendState(&blend_desc, Some(&mut blend)) }
            .map_err(backend_error("creating a blend state"))?;

        let depth_desc = match desc.depth {
            Some(depth) => D3D11_DEPTH_STENCIL_DESC {
                DepthEnable: true.into(),
                DepthWriteMask: if depth.write {
                    D3D11_DEPTH_WRITE_MASK_ALL
                } else {
                    D3D11_DEPTH_WRITE_MASK_ZERO
                },
                DepthFunc: compare_function(depth.compare),
                ..Default::default()
            },
            None => D3D11_DEPTH_STENCIL_DESC::default(),
        };
        let mut depth_state = None;
        // SAFETY: The description is valid and `depth_state` is a valid out pointer.
        unsafe { device.CreateDepthStencilState(&depth_desc, Some(&mut depth_state)) }
            .map_err(backend_error("creating a depth state"))?;

        Ok(RenderPipeline(Rc::new(PipelineInner {
            vertex: vertex.ok_or_else(|| missing("creating a vertex shader"))?,
            fragment: fragment.ok_or_else(|| missing("creating a pixel shader"))?,
            layout,
            rasterizer: rasterizer.ok_or_else(|| missing("creating a rasterizer state"))?,
            blend: blend.ok_or_else(|| missing("creating a blend state"))?,
            depth_state: depth_state.ok_or_else(|| missing("creating a depth state"))?,
            topology: match desc.topology {
                Topology::TriangleList => D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
                Topology::TriangleStrip => D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
            },
            strides: desc
                .vertex_buffers
                .iter()
                .map(|layout| layout.stride)
                .collect(),
            shader: shader.parsed.clone(),
            attachments: Attachments {
                colors: desc
                    .color_targets
                    .iter()
                    .map(|target| target.format)
                    .collect(),
                depth: desc.depth.map(|depth| depth.format),
                samples,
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
        shader
            .parsed
            .workgroup_size(desc.entry)
            .map_err(pipeline_error)?;
        let total = shader
            .parsed
            .workgroup_memory(desc.entry)
            .iter()
            .sum::<u64>();
        if total > MAX_WORKGROUP_MEMORY {
            return Err(pipeline_error(format!(
                "{total} bytes of workgroup memory exceed Direct3D 11's {MAX_WORKGROUP_MEMORY}"
            )));
        }
        let code = shader.code(desc.entry, naga::ShaderStage::Compute)?;
        let mut raw = None;
        // SAFETY: The code is DXBC compiled for the compute stage from the shader's HLSL.
        unsafe {
            self.0
                .device
                .CreateComputeShader(code, None, Some(&mut raw))
        }
        .map_err(backend_error("creating a compute shader"))?;
        Ok(ComputePipeline(Rc::new(ComputeInner {
            raw: raw.ok_or_else(|| missing("creating a compute shader"))?,
            shader: shader.parsed.clone(),
        })))
    }

    #[cfg(feature = "gpui")]
    pub(crate) fn window_queue(&self, window: &gpui::Window) -> Result<Queue, GpuError> {
        match window.gpu_context() {
            Some(gpui::GpuContext::Direct3D11 { device }) => {
                if device.as_raw() != self.0.device.as_raw() {
                    return Err(GpuError::DeviceMismatch);
                }
                Ok(Queue(device.as_raw().addr()))
            }
            _ => Err(GpuError::NoContext),
        }
    }

    pub(crate) fn begin_frame_on(&self, queue: &Queue) -> Result<Frame<'_>, GpuError> {
        if queue.0 != self.0.device.as_raw().addr() {
            return Err(GpuError::DeviceMismatch);
        }
        self.frame()
    }

    pub(crate) fn begin_default_frame(&self) -> Result<Frame<'_>, GpuError> {
        self.frame()
    }

    pub(crate) fn read_texture(&self, texture: &Texture, region: TextureRegion) -> ReadFuture {
        let read = || {
            let mut frame = self.frame()?;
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
        let mut frame = self.frame()?;
        let read = frame.encode_read(texture, region)?;
        frame.execute()?;
        read.data(&self.0.context)
            .inspect_err(|error| self.mark_lost(error))
    }

    fn mark_lost(&self, error: &GpuError) {
        if matches!(error, GpuError::DeviceLost) {
            self.0.lost.set(true);
        }
    }
}

fn typed_uav_load_formats(device: &ID3D11Device) -> Vec<TextureFormat> {
    let mut options = D3D11_FEATURE_DATA_D3D11_OPTIONS2::default();
    // SAFETY: `options` is the structure this feature query fills.
    let queried = unsafe {
        device.CheckFeatureSupport(
            D3D11_FEATURE_D3D11_OPTIONS2,
            (&raw mut options).cast(),
            size_of::<D3D11_FEATURE_DATA_D3D11_OPTIONS2>() as u32,
        )
    };
    if queried.is_err() || !options.TypedUAVLoadAdditionalFormats.as_bool() {
        return Vec::new();
    }
    [
        TextureFormat::Rgba8Unorm,
        TextureFormat::Rgba16Float,
        TextureFormat::Rgba32Float,
    ]
    .into_iter()
    .filter(|format| {
        let mut support = D3D11_FEATURE_DATA_FORMAT_SUPPORT2 {
            InFormat: dxgi_format(*format),
            OutFormatSupport2: 0,
        };
        // SAFETY: `support` is the structure this feature query fills.
        let queried = unsafe {
            device.CheckFeatureSupport(
                D3D11_FEATURE_FORMAT_SUPPORT2,
                (&raw mut support).cast(),
                size_of::<D3D11_FEATURE_DATA_FORMAT_SUPPORT2>() as u32,
            )
        };
        queried.is_ok()
            && support.OutFormatSupport2 & D3D11_FORMAT_SUPPORT2_UAV_TYPED_LOAD.0 as u32 != 0
    })
    .collect()
}

fn create_raw_buffer(
    device: &ID3D11Device,
    desc: &D3D11_BUFFER_DESC,
    initial: Option<&[u8]>,
) -> Result<ID3D11Buffer, GpuError> {
    let data = initial.map(|bytes| D3D11_SUBRESOURCE_DATA {
        pSysMem: bytes.as_ptr().cast(),
        SysMemPitch: 0,
        SysMemSlicePitch: 0,
    });
    let mut buffer = None;
    // SAFETY: When given, `initial` holds `ByteWidth` bytes.
    unsafe { device.CreateBuffer(desc, data.as_ref().map(ptr::from_ref), Some(&mut buffer)) }
        .map_err(backend_error("creating a buffer"))?;
    buffer.ok_or_else(|| missing("creating a buffer"))
}

fn set_name(object: &impl Interface, label: &str) {
    if let Ok(child) = object.cast::<ID3D11DeviceChild>() {
        // SAFETY: The debug name is copied from `label`'s bytes.
        unsafe {
            child
                .SetPrivateData(
                    &windows::Win32::Graphics::Direct3D::WKPDID_D3DDebugObjectName,
                    label.len() as u32,
                    Some(label.as_ptr().cast()),
                )
                .ok();
        }
    }
}

#[cfg(feature = "runtime_shaders")]
fn compile_at_runtime(
    _name: &str,
    parsed: &ParsedShader,
) -> Result<Vec<(String, Cow<'static, [u8]>)>, String> {
    use windows::Win32::Graphics::Direct3D::Fxc::{
        D3DCOMPILE_IEEE_STRICTNESS, D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile,
    };

    let (source, names) = parsed.to_hlsl()?;
    parsed
        .module
        .entry_points
        .iter()
        .map(|point| {
            let profile = match point.stage {
                naga::ShaderStage::Vertex => c"vs_5_0",
                naga::ShaderStage::Fragment => c"ps_5_0",
                naga::ShaderStage::Compute => c"cs_5_0",
                stage => return Err(format!("unsupported stage {stage:?}")),
            };
            let translated = &names
                .iter()
                .find(|(wgsl, _)| *wgsl == point.name)
                .ok_or_else(|| format!("{} wasn't translated", point.name))?
                .1;
            let entry = std::ffi::CString::new(translated.as_str()).map_err(|e| e.to_string())?;
            let mut code = None;
            let mut errors = None;
            // SAFETY: `source` outlives the call and the C strings are NUL-terminated.
            let result = unsafe {
                D3DCompile(
                    source.as_ptr().cast(),
                    source.len(),
                    PCSTR::null(),
                    None,
                    None,
                    PCSTR(entry.as_ptr().cast()),
                    PCSTR(profile.as_ptr().cast()),
                    D3DCOMPILE_IEEE_STRICTNESS | D3DCOMPILE_OPTIMIZATION_LEVEL3,
                    0,
                    &mut code,
                    Some(&mut errors),
                )
            };
            let bytes = |blob: &windows::Win32::Graphics::Direct3D::ID3DBlob| {
                // SAFETY: A blob's pointer and size describe its live contents.
                unsafe {
                    std::slice::from_raw_parts(
                        blob.GetBufferPointer().cast::<u8>(),
                        blob.GetBufferSize(),
                    )
                    .to_vec()
                }
            };
            if let Err(error) = result {
                let message = errors
                    .as_ref()
                    .map(|blob| String::from_utf8_lossy(&bytes(blob)).into_owned())
                    .unwrap_or_default();
                return Err(format!("compiling {}: {error} {message}", point.name));
            }
            let code = code.ok_or_else(|| format!("compiling {} produced nothing", point.name))?;
            Ok((point.name.clone(), Cow::Owned(bytes(&code))))
        })
        .collect()
}

#[cfg(not(feature = "runtime_shaders"))]
fn compile_at_runtime(
    name: &str,
    _: &ParsedShader,
) -> Result<Vec<(String, Cow<'static, [u8]>)>, String> {
    panic!(
        "shader {name} has no precompiled DXBC: compile it with gpui_native_gpu::build \
         or enable the runtime_shaders feature"
    )
}

#[derive(Clone)]
pub(crate) struct Queue(usize);

#[derive(Default)]
struct TextureViews {
    sampled: OnceCell<ID3D11ShaderResourceView>,
    sampled_array: OnceCell<ID3D11ShaderResourceView>,
    storage: OnceCell<ID3D11UnorderedAccessView>,
    storage_array: OnceCell<ID3D11UnorderedAccessView>,
    render_target: OnceCell<ID3D11RenderTargetView>,
    depth: OnceCell<ID3D11DepthStencilView>,
}

pub(crate) struct Texture {
    raw: ID3D11Texture2D,
    pub(crate) desc: TextureInfo,
    format: DXGI_FORMAT,
    views: TextureViews,
}

fn view<T>(
    cell: &OnceCell<T>,
    create: impl FnOnce(&mut Option<T>) -> windows::core::Result<()>,
) -> Result<&T, GpuError> {
    if let Some(view) = cell.get() {
        return Ok(view);
    }
    let mut view = None;
    create(&mut view).map_err(backend_error("creating a texture view"))?;
    let view = view.ok_or_else(|| missing("creating a texture view"))?;
    Ok(cell.get_or_init(|| view))
}

impl Texture {
    fn device(&self) -> Result<ID3D11Device, GpuError> {
        // SAFETY: Every resource belongs to a device.
        unsafe { self.raw.GetDevice() }.map_err(backend_error("getting a texture's device"))
    }

    fn shader_resource(&self, arrayed: bool) -> Result<&ID3D11ShaderResourceView, GpuError> {
        let array = arrayed || self.desc.array_layers > 1;
        let cell = if array {
            &self.views.sampled_array
        } else {
            &self.views.sampled
        };
        let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: self.format,
            ViewDimension: if array {
                D3D11_SRV_DIMENSION_TEXTURE2DARRAY
            } else {
                D3D11_SRV_DIMENSION_TEXTURE2D
            },
            Anonymous: if array {
                D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D11_TEX2D_ARRAY_SRV {
                        MostDetailedMip: 0,
                        MipLevels: self.desc.mip_levels,
                        FirstArraySlice: 0,
                        ArraySize: self.desc.array_layers,
                    },
                }
            } else {
                D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_SRV {
                        MostDetailedMip: 0,
                        MipLevels: self.desc.mip_levels,
                    },
                }
            },
        };
        let device = self.device()?;
        // SAFETY: The texture has the shader resource binding and the view covers it.
        view(cell, |out| unsafe {
            device.CreateShaderResourceView(&self.raw, Some(&desc), Some(out))
        })
    }

    fn unordered_access(&self, arrayed: bool) -> Result<&ID3D11UnorderedAccessView, GpuError> {
        let array = arrayed || self.desc.array_layers > 1;
        let cell = if array {
            &self.views.storage_array
        } else {
            &self.views.storage
        };
        let desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
            Format: self.format,
            ViewDimension: if array {
                D3D11_UAV_DIMENSION_TEXTURE2DARRAY
            } else {
                D3D11_UAV_DIMENSION_TEXTURE2D
            },
            Anonymous: if array {
                D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture2DArray: D3D11_TEX2D_ARRAY_UAV {
                        MipSlice: 0,
                        FirstArraySlice: 0,
                        ArraySize: self.desc.array_layers,
                    },
                }
            } else {
                D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_UAV { MipSlice: 0 },
                }
            },
        };
        let device = self.device()?;
        // SAFETY: The texture has the unordered access binding and the view covers level 0.
        view(cell, |out| unsafe {
            device.CreateUnorderedAccessView(&self.raw, Some(&desc), Some(out))
        })
    }

    fn render_target(&self) -> Result<&ID3D11RenderTargetView, GpuError> {
        let desc = (self.desc.array_layers > 1).then(|| D3D11_RENDER_TARGET_VIEW_DESC {
            Format: self.format,
            ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2DARRAY,
            Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 {
                Texture2DArray: D3D11_TEX2D_ARRAY_RTV {
                    MipSlice: 0,
                    FirstArraySlice: 0,
                    ArraySize: 1,
                },
            },
        });
        let device = self.device()?;
        // SAFETY: The texture has the render target binding and the view covers level 0, layer 0.
        view(&self.views.render_target, |out| unsafe {
            device.CreateRenderTargetView(&self.raw, desc.as_ref().map(ptr::from_ref), Some(out))
        })
    }

    fn depth_stencil(&self) -> Result<&ID3D11DepthStencilView, GpuError> {
        let desc = (self.desc.array_layers > 1).then(|| D3D11_DEPTH_STENCIL_VIEW_DESC {
            Format: self.format,
            ViewDimension: D3D11_DSV_DIMENSION_TEXTURE2DARRAY,
            Flags: 0,
            Anonymous: D3D11_DEPTH_STENCIL_VIEW_DESC_0 {
                Texture2DArray: D3D11_TEX2D_ARRAY_DSV {
                    MipSlice: 0,
                    FirstArraySlice: 0,
                    ArraySize: 1,
                },
            },
        });
        let device = self.device()?;
        // SAFETY: The texture has the depth stencil binding and the view covers level 0, layer 0.
        view(&self.views.depth, |out| unsafe {
            device.CreateDepthStencilView(&self.raw, desc.as_ref().map(ptr::from_ref), Some(out))
        })
    }

    #[cfg(feature = "gpui")]
    pub(crate) fn external(&self) -> Result<gpui::ExternalTexture, GpuError> {
        Ok(gpui::ExternalTexture::Direct3D11(self.raw.clone()))
    }
}

#[derive(Default)]
struct BufferViews {
    constants: HashMap<u64, ID3D11Buffer>,
    sampled: HashMap<u64, ID3D11ShaderResourceView>,
    storage: HashMap<u64, ID3D11UnorderedAccessView>,
}

pub(crate) struct Buffer {
    raw: ID3D11Buffer,
    pub(crate) size: u64,
    usage: BufferUsage,
    views: RefCell<BufferViews>,
}

impl Buffer {
    fn device(&self) -> Result<ID3D11Device, GpuError> {
        // SAFETY: Every resource belongs to a device.
        unsafe { self.raw.GetDevice() }.map_err(backend_error("getting a buffer's device"))
    }

    fn constants_from(
        &self,
        context: &ID3D11DeviceContext,
        offset: u64,
    ) -> Result<ID3D11Buffer, GpuError> {
        let length = (self.size - offset).min(MAX_CONSTANT_BUFFER_BYTES);
        let width = length.next_multiple_of(16);
        let cached = self.views.borrow().constants.get(&offset).cloned();
        let constants = match cached {
            Some(constants) => constants,
            None => {
                let constants = create_raw_buffer(
                    &self.device()?,
                    &D3D11_BUFFER_DESC {
                        ByteWidth: width as u32,
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                        ..Default::default()
                    },
                    None,
                )?;
                self.views
                    .borrow_mut()
                    .constants
                    .insert(offset, constants.clone());
                constants
            }
        };
        let source = D3D11_BOX {
            left: offset as u32,
            top: 0,
            front: 0,
            right: (offset + width).min(self.size.next_multiple_of(16)) as u32,
            bottom: 1,
            back: 1,
        };
        // SAFETY: The box lies within the buffer and fits the constant buffer.
        unsafe {
            context.CopySubresourceRegion(&constants, 0, 0, 0, 0, &self.raw, 0, Some(&source));
        }
        Ok(constants)
    }

    fn shader_resource(&self, offset: u64) -> Result<ID3D11ShaderResourceView, GpuError> {
        if let Some(view) = self.views.borrow().sampled.get(&offset) {
            return Ok(view.clone());
        }
        let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D11_SRV_DIMENSION_BUFFEREX,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                BufferEx: D3D11_BUFFEREX_SRV {
                    FirstElement: (offset / 4) as u32,
                    NumElements: ((self.size - offset) / 4) as u32,
                    Flags: D3D11_BUFFEREX_SRV_FLAG_RAW.0 as u32,
                },
            },
        };
        let mut view = None;
        // SAFETY: The buffer allows raw views and the view lies within it.
        unsafe {
            self.device()?
                .CreateShaderResourceView(&self.raw, Some(&desc), Some(&mut view))
        }
        .map_err(backend_error("creating a buffer view"))?;
        let view = view.ok_or_else(|| missing("creating a buffer view"))?;
        self.views.borrow_mut().sampled.insert(offset, view.clone());
        Ok(view)
    }

    fn unordered_access(&self, offset: u64) -> Result<ID3D11UnorderedAccessView, GpuError> {
        if let Some(view) = self.views.borrow().storage.get(&offset) {
            return Ok(view.clone());
        }
        let desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
            Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D11_BUFFER_UAV {
                    FirstElement: (offset / 4) as u32,
                    NumElements: ((self.size - offset) / 4) as u32,
                    Flags: D3D11_BUFFER_UAV_FLAG_RAW.0 as u32,
                },
            },
        };
        let mut view = None;
        // SAFETY: The buffer allows raw views and the view lies within it.
        unsafe {
            self.device()?
                .CreateUnorderedAccessView(&self.raw, Some(&desc), Some(&mut view))
        }
        .map_err(backend_error("creating a buffer view"))?;
        let view = view.ok_or_else(|| missing("creating a buffer view"))?;
        self.views.borrow_mut().storage.insert(offset, view.clone());
        Ok(view)
    }
}

pub(crate) struct Sampler {
    raw: ID3D11SamplerState,
}

pub(crate) struct Shader {
    name: String,
    parsed: Rc<ParsedShader>,
    entries: Vec<(String, Cow<'static, [u8]>)>,
}

impl Shader {
    fn code(&self, entry: &str, stage: naga::ShaderStage) -> Result<&[u8], GpuError> {
        let error = |message: String| GpuError::Shader {
            name: self.name.clone(),
            message,
        };
        if self.parsed.stage(entry) != Some(stage) {
            return Err(error(format!("no {stage:?} entry point named {entry}")));
        }
        self.entries
            .iter()
            .find(|(name, _)| name == entry)
            .map(|(_, code)| &**code)
            .ok_or_else(|| error(format!("entry point {entry} has no DXBC")))
    }
}

#[derive(Clone, PartialEq)]
struct Attachments {
    colors: Vec<TextureFormat>,
    depth: Option<TextureFormat>,
    samples: u32,
}

struct PipelineInner {
    vertex: ID3D11VertexShader,
    fragment: ID3D11PixelShader,
    layout: Option<ID3D11InputLayout>,
    rasterizer: ID3D11RasterizerState,
    blend: ID3D11BlendState,
    depth_state: ID3D11DepthStencilState,
    topology: D3D_PRIMITIVE_TOPOLOGY,
    strides: Vec<u32>,
    shader: Rc<ParsedShader>,
    attachments: Attachments,
}

pub(crate) struct RenderPipeline(Rc<PipelineInner>);

struct ComputeInner {
    raw: ID3D11ComputeShader,
    shader: Rc<ParsedShader>,
}

pub(crate) struct ComputePipeline(Rc<ComputeInner>);

pub(crate) struct Frame<'a> {
    device: &'a Device,
    context: Option<ID3D11DeviceContext>,
    reads: Vec<(PendingRead, ReadCompleter)>,
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        if let Some(context) = self.context.take() {
            let mut discarded = None;
            // SAFETY: The list is dropped unexecuted.
            unsafe { context.FinishCommandList(false, Some(&mut discarded)) }.ok();
        }
    }
}

impl Frame<'_> {
    fn context(&self) -> &ID3D11DeviceContext {
        self.context.as_ref().expect("held until submitted")
    }

    pub(crate) fn queue_key(&self) -> usize {
        self.device.0.context.as_raw().addr()
    }

    fn update(
        &self,
        resource: &impl Interface,
        subresource: u32,
        destination: &D3D11_BOX,
        data: *const u8,
        row_pitch: u32,
        texel: u32,
    ) -> Result<(), GpuError> {
        let resource: ID3D11Resource = resource
            .cast()
            .map_err(backend_error("getting a resource"))?;
        let mut source = data;
        if !self.device.0.driver_command_lists {
            // Runtimes that emulate command lists apply the destination offset to the source too.
            let skipped = destination.top as usize * row_pitch as usize
                + destination.left as usize * texel as usize;
            source = source.wrapping_sub(skipped);
        }
        // SAFETY: The caller checked that `data` holds the box's rows `row_pitch` apart.
        unsafe {
            self.context().UpdateSubresource(
                &resource,
                subresource,
                Some(destination),
                source.cast::<c_void>(),
                row_pitch,
                0,
            );
        }
        Ok(())
    }

    pub(crate) fn write_buffer(
        &mut self,
        buffer: &Buffer,
        offset: u64,
        data: &[u8],
    ) -> Result<(), GpuError> {
        let destination = D3D11_BOX {
            left: offset as u32,
            top: 0,
            front: 0,
            right: (offset + data.len() as u64) as u32,
            bottom: 1,
            back: 1,
        };
        self.update(&buffer.raw, 0, &destination, data.as_ptr(), 0, 1)
    }

    pub(crate) fn write_texture(
        &mut self,
        texture: &Texture,
        region: TextureRegion,
        data: &[u8],
        bytes_per_row: usize,
    ) -> Result<(), GpuError> {
        if texture.desc.format.is_depth() {
            return Err(GpuError::Unsupported("writing depth textures"));
        }
        let row_pitch = u32::try_from(bytes_per_row)
            .map_err(|_| GpuError::InvalidArgument(format!("{bytes_per_row} bytes per row")))?;
        self.update(
            &texture.raw,
            subresource(texture, region.mip, region.layer),
            &region_box(region),
            data.as_ptr(),
            row_pitch,
            texture.desc.format.bytes_per_texel() as u32,
        )
    }

    pub(crate) fn copy_texture(
        &mut self,
        source: &Texture,
        source_region: TextureRegion,
        destination: &Texture,
        destination_region: TextureRegion,
    ) -> Result<(), GpuError> {
        // SAFETY: Both regions were checked against their textures and have the same size.
        unsafe {
            self.context().CopySubresourceRegion(
                &destination.raw,
                subresource(
                    destination,
                    destination_region.mip,
                    destination_region.layer,
                ),
                destination_region.x,
                destination_region.y,
                0,
                &source.raw,
                subresource(source, source_region.mip, source_region.layer),
                Some(&region_box(source_region)),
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
        let view = texture.shader_resource(false)?;
        // SAFETY: The texture was created with the generate-mips flag.
        unsafe { self.context().GenerateMips(view) };
        Ok(())
    }

    fn encode_read(
        &mut self,
        texture: &Texture,
        region: TextureRegion,
    ) -> Result<PendingRead, GpuError> {
        let depth = texture.desc.format.is_depth();
        if depth {
            let level = |extent: u32| (extent >> region.mip).max(1);
            if region.x != 0
                || region.y != 0
                || region.width != level(texture.desc.size.width)
                || region.height != level(texture.desc.size.height)
            {
                return Err(GpuError::Unsupported("reading part of a depth texture"));
            }
        }
        let staging = self.device.0.staging.take(
            &self.device.0.device,
            texture.desc.format,
            region.width,
            region.height,
        )?;
        let source_box = region_box(region);
        // SAFETY: The region lies within the texture and the staging texture is at least as
        // large; depth copies take whole subresources of equal size.
        unsafe {
            self.context().CopySubresourceRegion(
                staging.raw(),
                0,
                0,
                0,
                0,
                &texture.raw,
                subresource(texture, region.mip, region.layer),
                (!depth).then_some(ptr::from_ref(&source_box)),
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

    pub(crate) fn render_pass(
        &mut self,
        desc: &RenderPassDesc<'_>,
    ) -> Result<RenderPass<'_>, GpuError> {
        let context = self.context();
        let mut targets = Vec::with_capacity(desc.color.len());
        let mut resolves = Vec::new();
        for attachment in desc.color {
            let texture = &attachment.texture.0;
            let view = texture.render_target()?;
            if let LoadOp::Clear(color) = attachment.load {
                // SAFETY: The view is a live render target view.
                unsafe { context.ClearRenderTargetView(view, &color.map(|value| value as f32)) };
            }
            if let Some(resolve) = attachment.resolve {
                resolves.push((texture.raw.clone(), resolve.0.raw.clone(), texture.format));
            }
            targets.push(Some(view.clone()));
        }
        let depth = match &desc.depth {
            Some(attachment) => {
                let view = attachment.texture.0.depth_stencil()?;
                if let LoadOp::Clear(value) = attachment.load {
                    // SAFETY: The view is a live depth stencil view.
                    unsafe { context.ClearDepthStencilView(view, D3D11_CLEAR_DEPTH.0, value, 0) };
                }
                Some(view.clone())
            }
            None => None,
        };
        let first = desc
            .color
            .first()
            .map(|attachment| attachment.texture)
            .or(desc.depth.map(|depth| depth.texture))
            .expect("validated to have an attachment");
        let size = first.size();
        // SAFETY: The views are live and match in size and sample count.
        unsafe {
            context.OMSetRenderTargets(Some(&targets), depth.as_ref());
            context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.,
                TopLeftY: 0.,
                Width: size.width as f32,
                Height: size.height as f32,
                MinDepth: 0.,
                MaxDepth: 1.,
            }]));
            context.VSSetConstantBuffers(
                SPECIAL_CONSTANTS_REGISTER,
                Some(&[Some(self.device.0.special_constants.clone())]),
            );
        }
        Ok(RenderPass {
            context,
            special_constants: &self.device.0.special_constants,
            special: None,
            pipeline: None,
            index_count: None,
            resolves,
            attachments: Attachments {
                colors: desc
                    .color
                    .iter()
                    .map(|attachment| attachment.texture.format())
                    .collect(),
                depth: desc.depth.map(|depth| depth.texture.format()),
                samples: first.sample_count(),
            },
        })
    }

    pub(crate) fn compute_pass(&mut self) -> Result<ComputePass<'_>, GpuError> {
        if !self.device.0.compute {
            return Err(GpuError::Unsupported("compute"));
        }
        let context = self.context();
        // SAFETY: The special constants buffer is live.
        unsafe {
            context.CSSetConstantBuffers(
                SPECIAL_CONSTANTS_REGISTER,
                Some(&[Some(self.device.0.special_constants.clone())]),
            );
        }
        Ok(ComputePass {
            context,
            special_constants: &self.device.0.special_constants,
            special: None,
            pipeline: None,
        })
    }

    fn execute(&mut self) -> Result<(), GpuError> {
        let context = self.context.take().expect("held until submitted");
        let mut list = None;
        // SAFETY: Finishing hands the recorded commands to `list`.
        unsafe { context.FinishCommandList(false, Some(&mut list)) }
            .map_err(backend_error("finishing a frame"))?;
        let list = list.ok_or_else(|| missing("finishing a frame"))?;
        // SAFETY: The list was recorded for this device and the immediate context is used on the
        // thread that paints, as `GpuDevice` isn't `Send`.
        unsafe { self.device.0.context.ExecuteCommandList(&list, true) };
        self.device.check_lost()
    }

    pub(crate) fn submit(mut self) -> Result<(), GpuError> {
        self.execute()?;
        let reads = std::mem::take(&mut self.reads);
        if reads.is_empty() {
            return Ok(());
        }
        let inner = &self.device.0;
        let mut query = None;
        // SAFETY: The description is valid and `query` is a valid out pointer.
        unsafe {
            inner.device.CreateQuery(
                &D3D11_QUERY_DESC {
                    Query: D3D11_QUERY_EVENT,
                    MiscFlags: 0,
                },
                Some(&mut query),
            )
        }
        .map_err(backend_error("creating a query"))?;
        let query = query.ok_or_else(|| missing("creating a query"))?;
        // SAFETY: The event query ends after the executed frame; flushing hands it to the GPU.
        unsafe {
            inner.context.End(&query);
            inner.context.Flush();
        }
        SUBMITTED.with(|submitted| {
            submitted.borrow_mut().push(Submitted {
                context: inner.context.clone(),
                query,
                reads,
                lost: inner.lost.clone(),
            })
        });
        Ok(())
    }
}

fn set_special(
    context: &ID3D11DeviceContext,
    buffer: &ID3D11Buffer,
    current: &mut Option<[u32; 4]>,
    values: [u32; 4],
) {
    if *current == Some(values) {
        return;
    }
    *current = Some(values);
    // SAFETY: The constant buffer is 16 bytes and updated whole.
    unsafe {
        context.UpdateSubresource(buffer, 0, None, values.as_ptr().cast(), 0, 0);
    }
}

pub(crate) struct RenderPass<'a> {
    context: &'a ID3D11DeviceContext,
    special_constants: &'a ID3D11Buffer,
    special: Option<[u32; 4]>,
    pipeline: Option<Rc<PipelineInner>>,
    index_count: Option<u64>,
    resolves: Vec<(ID3D11Texture2D, ID3D11Texture2D, DXGI_FORMAT)>,
    attachments: Attachments,
}

impl Drop for RenderPass<'_> {
    fn drop(&mut self) {
        // SAFETY: Resolves read multisampled attachments into single-sample textures of the same
        // size and format, and clearing the state unbinds the pass's resources.
        unsafe {
            for (source, destination, format) in &self.resolves {
                self.context
                    .ResolveSubresource(destination, 0, source, 0, *format);
            }
            self.context.ClearState();
        }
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
        // SAFETY: Every state object is live and belongs to this device.
        unsafe {
            self.context.IASetInputLayout(inner.layout.as_ref());
            self.context.IASetPrimitiveTopology(inner.topology);
            self.context.VSSetShader(&inner.vertex, None);
            self.context.PSSetShader(&inner.fragment, None);
            self.context.RSSetState(&inner.rasterizer);
            self.context
                .OMSetBlendState(&inner.blend, None, 0xffff_ffff);
            self.context.OMSetDepthStencilState(&inner.depth_state, 0);
        }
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
        let Some(&stride) = pipeline.strides.get(slot as usize) else {
            return Err(GpuError::InvalidArgument(format!(
                "vertex buffer slot {slot} isn't in the pipeline's layout"
            )));
        };
        if !buffer.usage.contains(BufferUsage::VERTEX) || offset >= buffer.size {
            return Err(GpuError::InvalidArgument(format!(
                "vertex buffer slot {slot} or offset {offset} doesn't fit the pipeline and buffer"
            )));
        }
        let offset = offset as u32;
        // SAFETY: The slot is one of the layout's and the offset lies within the buffer.
        unsafe {
            self.context.IASetVertexBuffers(
                slot,
                1,
                Some(&Some(buffer.raw.clone())),
                Some(&stride),
                Some(&offset),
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
        let register = entry.hlsl_register;
        match entry.kind {
            BindingKind::Uniform => {
                let constants = Some(buffer.constants_from(self.context, offset)?);
                // SAFETY: The register comes from the shader's binding table.
                unsafe {
                    if entry.vertex {
                        self.context
                            .VSSetConstantBuffers(register, Some(std::slice::from_ref(&constants)));
                    }
                    if entry.fragment {
                        self.context
                            .PSSetConstantBuffers(register, Some(std::slice::from_ref(&constants)));
                    }
                }
            }
            BindingKind::Storage { writable: false } => {
                let view = Some(buffer.shader_resource(offset)?);
                // SAFETY: The register comes from the shader's binding table.
                unsafe {
                    if entry.vertex {
                        self.context
                            .VSSetShaderResources(register, Some(std::slice::from_ref(&view)));
                    }
                    if entry.fragment {
                        self.context
                            .PSSetShaderResources(register, Some(std::slice::from_ref(&view)));
                    }
                }
            }
            _ => return Err(GpuError::Unsupported("writable storage in render passes")),
        }
        Ok(())
    }

    pub(crate) fn set_texture(&mut self, binding: u32, texture: &Texture) -> Result<(), GpuError> {
        let entry = texture_binding(self.shader(), binding, texture)?;
        if entry.kind != BindingKind::Texture {
            return Err(GpuError::Unsupported("storage textures in render passes"));
        }
        let view = Some(texture.shader_resource(entry.arrayed)?.clone());
        let register = entry.hlsl_register;
        // SAFETY: The register comes from the shader's binding table.
        unsafe {
            if entry.vertex {
                self.context
                    .VSSetShaderResources(register, Some(std::slice::from_ref(&view)));
            }
            if entry.fragment {
                self.context
                    .PSSetShaderResources(register, Some(std::slice::from_ref(&view)));
            }
        }
        Ok(())
    }

    pub(crate) fn set_sampler(&mut self, binding: u32, sampler: &Sampler) -> Result<(), GpuError> {
        let entry = find_binding(self.shader(), binding, |kind| kind == BindingKind::Sampler)?;
        let raw = Some(sampler.raw.clone());
        // SAFETY: The register comes from the shader's binding table.
        unsafe {
            if entry.vertex {
                self.context
                    .VSSetSamplers(entry.hlsl_register, Some(std::slice::from_ref(&raw)));
            }
            if entry.fragment {
                self.context
                    .PSSetSamplers(entry.hlsl_register, Some(std::slice::from_ref(&raw)));
            }
        }
        Ok(())
    }

    pub(crate) fn set_viewport(&mut self, viewport: Viewport) {
        // SAFETY: Viewports have no preconditions.
        unsafe {
            self.context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: viewport.x,
                TopLeftY: viewport.y,
                Width: viewport.width,
                Height: viewport.height,
                MinDepth: viewport.min_depth,
                MaxDepth: viewport.max_depth,
            }]));
        }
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
        let raw_format = match format {
            IndexFormat::Uint16 => DXGI_FORMAT_R16_UINT,
            IndexFormat::Uint32 => DXGI_FORMAT_R32_UINT,
        };
        // SAFETY: The offset lies within the buffer.
        unsafe {
            self.context
                .IASetIndexBuffer(&buffer.raw, raw_format, offset as u32);
        }
        self.index_count = Some((buffer.size - offset) / format.size());
        Ok(())
    }

    fn ready(&self) -> Result<(), GpuError> {
        if self.pipeline.is_none() {
            return Err(GpuError::InvalidArgument(
                "set a pipeline before drawing".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn draw_indexed(
        &mut self,
        indices: Range<u32>,
        base_vertex: i32,
    ) -> Result<(), GpuError> {
        self.ready()?;
        let count = self.index_count.ok_or_else(|| {
            GpuError::InvalidArgument("set an index buffer before an indexed draw".into())
        })?;
        if u64::from(indices.end) > count {
            return Err(GpuError::InvalidArgument(format!(
                "indices {indices:?} run past the {count} in the index buffer"
            )));
        }
        set_special(
            self.context,
            self.special_constants,
            &mut self.special,
            [base_vertex as u32, 0, 0, 0],
        );
        // SAFETY: The index range lies within the bound buffer.
        unsafe {
            self.context
                .DrawIndexed(indices.len() as u32, indices.start, base_vertex);
        }
        Ok(())
    }

    pub(crate) fn draw(&mut self, vertices: Range<u32>) -> Result<(), GpuError> {
        self.ready()?;
        set_special(
            self.context,
            self.special_constants,
            &mut self.special,
            [vertices.start, 0, 0, 0],
        );
        // SAFETY: The pipeline is set; Direct3D bounds vertex reads by the bound buffers.
        unsafe { self.context.Draw(vertices.len() as u32, vertices.start) };
        Ok(())
    }
}

pub(crate) struct ComputePass<'a> {
    context: &'a ID3D11DeviceContext,
    special_constants: &'a ID3D11Buffer,
    special: Option<[u32; 4]>,
    pipeline: Option<Rc<ComputeInner>>,
}

impl Drop for ComputePass<'_> {
    fn drop(&mut self) {
        // SAFETY: Clearing the state unbinds the pass's resources.
        unsafe { self.context.ClearState() };
    }
}

impl ComputePass<'_> {
    fn shader(&self) -> Option<&ParsedShader> {
        self.pipeline.as_deref().map(|pipeline| &*pipeline.shader)
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: &ComputePipeline) -> Result<(), GpuError> {
        // SAFETY: The shader is live and belongs to this device.
        unsafe { self.context.CSSetShader(&pipeline.0.raw, None) };
        self.pipeline = Some(pipeline.0.clone());
        Ok(())
    }

    fn set_unordered_access(&self, register: u32, view: ID3D11UnorderedAccessView) {
        let view = Some(view);
        // SAFETY: The register comes from the shader's binding table; no initial counts are used.
        unsafe {
            self.context
                .CSSetUnorderedAccessViews(register, 1, Some(&view), None);
        }
    }

    pub(crate) fn set_buffer(
        &mut self,
        binding: u32,
        buffer: &Buffer,
        offset: u64,
    ) -> Result<(), GpuError> {
        let entry = buffer_binding(self.shader(), binding, buffer, offset)?;
        if !entry.compute {
            return Ok(());
        }
        let register = entry.hlsl_register;
        match entry.kind {
            BindingKind::Uniform => {
                let constants = Some(buffer.constants_from(self.context, offset)?);
                // SAFETY: The register comes from the shader's binding table.
                unsafe {
                    self.context
                        .CSSetConstantBuffers(register, Some(std::slice::from_ref(&constants)));
                }
            }
            BindingKind::Storage { writable: false } => {
                let view = Some(buffer.shader_resource(offset)?);
                // SAFETY: The register comes from the shader's binding table.
                unsafe {
                    self.context
                        .CSSetShaderResources(register, Some(std::slice::from_ref(&view)));
                }
            }
            _ => self.set_unordered_access(register, buffer.unordered_access(offset)?),
        }
        Ok(())
    }

    pub(crate) fn set_texture(&mut self, binding: u32, texture: &Texture) -> Result<(), GpuError> {
        let entry = texture_binding(self.shader(), binding, texture)?;
        if !entry.compute {
            return Ok(());
        }
        let register = entry.hlsl_register;
        if entry.kind == BindingKind::Texture {
            let view = Some(texture.shader_resource(entry.arrayed)?.clone());
            // SAFETY: The register comes from the shader's binding table.
            unsafe {
                self.context
                    .CSSetShaderResources(register, Some(std::slice::from_ref(&view)));
            }
        } else {
            self.set_unordered_access(register, texture.unordered_access(entry.arrayed)?.clone());
        }
        Ok(())
    }

    pub(crate) fn set_sampler(&mut self, binding: u32, sampler: &Sampler) -> Result<(), GpuError> {
        let entry = find_binding(self.shader(), binding, |kind| kind == BindingKind::Sampler)?;
        if entry.compute {
            let raw = Some(sampler.raw.clone());
            // SAFETY: The register comes from the shader's binding table.
            unsafe {
                self.context
                    .CSSetSamplers(entry.hlsl_register, Some(std::slice::from_ref(&raw)));
            }
        }
        Ok(())
    }

    pub(crate) fn dispatch(&mut self, groups: [u32; 3]) -> Result<(), GpuError> {
        if self.pipeline.is_none() {
            return Err(GpuError::InvalidArgument(
                "set a pipeline before dispatching".into(),
            ));
        }
        let [x, y, z] = groups;
        set_special(
            self.context,
            self.special_constants,
            &mut self.special,
            [x, y, z, 0],
        );
        // SAFETY: The pipeline is set and the group counts are within Direct3D 11's limits.
        unsafe { self.context.Dispatch(x, y, z) };
        Ok(())
    }
}

fn vertex_format(format: VertexFormat) -> DXGI_FORMAT {
    match format {
        VertexFormat::Float32 => DXGI_FORMAT_R32_FLOAT,
        VertexFormat::Float32x2 => DXGI_FORMAT_R32G32_FLOAT,
        VertexFormat::Float32x3 => DXGI_FORMAT_R32G32B32_FLOAT,
        VertexFormat::Float32x4 => DXGI_FORMAT_R32G32B32A32_FLOAT,
        VertexFormat::Uint32 => DXGI_FORMAT_R32_UINT,
    }
}

fn blend_factor(factor: BlendFactor) -> D3D11_BLEND {
    match factor {
        BlendFactor::Zero => D3D11_BLEND_ZERO,
        BlendFactor::One => D3D11_BLEND_ONE,
        BlendFactor::SrcAlpha => D3D11_BLEND_SRC_ALPHA,
        BlendFactor::OneMinusSrcAlpha => D3D11_BLEND_INV_SRC_ALPHA,
        BlendFactor::DstAlpha => D3D11_BLEND_DEST_ALPHA,
        BlendFactor::OneMinusDstAlpha => D3D11_BLEND_INV_DEST_ALPHA,
    }
}

fn blend_op(op: BlendOp) -> D3D11_BLEND_OP {
    match op {
        BlendOp::Add => D3D11_BLEND_OP_ADD,
        BlendOp::Subtract => D3D11_BLEND_OP_SUBTRACT,
        BlendOp::Max => D3D11_BLEND_OP_MAX,
    }
}

fn compare_function(compare: CompareFunction) -> D3D11_COMPARISON_FUNC {
    match compare {
        CompareFunction::Always => D3D11_COMPARISON_ALWAYS,
        CompareFunction::Less => D3D11_COMPARISON_LESS,
        CompareFunction::LessEqual => D3D11_COMPARISON_LESS_EQUAL,
        CompareFunction::Greater => D3D11_COMPARISON_GREATER,
        CompareFunction::GreaterEqual => D3D11_COMPARISON_GREATER_EQUAL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Extent;
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll},
    };
    use windows::Win32::{Foundation::HMODULE, Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE};

    fn device() -> Device {
        let mut device = None;
        // SAFETY: `device` is a valid out pointer.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
            .unwrap();
        }
        Device::from_raw(device.unwrap()).unwrap()
    }

    fn pooled(device: &Device) -> Vec<(u32, u32, usize)> {
        device
            .0
            .staging
            .0
            .borrow()
            .free
            .iter()
            .map(|(key, texture)| (key.width, key.height, texture.as_raw().addr()))
            .collect()
    }

    fn wait(future: ReadFuture) -> Result<TextureData, GpuError> {
        let mut future = pin!(future);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(result) = future.as_mut().poll(&mut cx) {
                return result;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn texture(device: &Device, side: u32) -> Texture {
        device
            .create_texture(&TextureDesc::new(
                Extent::new(side, side),
                TextureFormat::Rgba8Unorm,
                TextureUsage::SAMPLED,
            ))
            .unwrap()
    }

    fn whole(side: u32) -> TextureRegion {
        TextureRegion {
            width: side,
            height: side,
            ..Default::default()
        }
    }

    #[test]
    fn reads_reuse_staging_textures() {
        let device = device();
        let small = texture(&device, 64);
        device.read_texture_blocking(&small, whole(64)).unwrap();
        let first = pooled(&device);
        assert_eq!(first.len(), 1);
        assert_eq!((first[0].0, first[0].1), (64, 64));
        wait(device.read_texture(&small, whole(64))).unwrap();
        assert_eq!(pooled(&device), first);

        let mut frame = device.begin_default_frame().unwrap();
        let dropped = frame.read_texture(&small, whole(64));
        assert!(pooled(&device).is_empty());
        drop(frame);
        assert!(matches!(wait(dropped), Err(GpuError::Dropped)));
        assert_eq!(pooled(&device), first);

        let canceled = device.read_texture(&small, whole(64));
        drop(canceled);
        let start = std::time::Instant::now();
        while pooled(&device).is_empty() {
            assert!(
                start.elapsed().as_secs() < 5,
                "the canceled read kept its texture"
            );
            poll_reads();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(pooled(&device), first);

        let odd = TextureRegion {
            width: 40,
            height: 33,
            ..Default::default()
        };
        device.read_texture_blocking(&small, odd).unwrap();
        let sizes: Vec<_> = pooled(&device).iter().map(|(w, h, _)| (*w, *h)).collect();
        assert_eq!(sizes, [(64, 64)]);
        let large = texture(&device, 512);
        device.read_texture_blocking(&large, whole(512)).unwrap();
        let sizes: Vec<_> = pooled(&device).iter().map(|(w, h, _)| (*w, *h)).collect();
        assert_eq!(sizes, [(64, 64), (512, 512)]);
    }

    #[test]
    fn the_pool_keeps_at_most_its_budget() {
        let device = device();
        let staging = Staging::new();
        let side = 2048;
        let held: Vec<_> = (0..5)
            .map(|_| {
                staging
                    .take(&device.0.device, TextureFormat::Rgba8Unorm, side, side)
                    .unwrap()
            })
            .collect();
        drop(held);
        let pool = staging.0.borrow();
        assert_eq!(pool.free.len(), 4);
        assert_eq!(pool.bytes, STAGING_POOL_BYTES);
    }

    #[test]
    fn a_lost_device_changes_generation_and_refuses_work() {
        let device = device();
        assert_eq!(device.generation(), 0);
        device.0.lost.set(true);
        assert_eq!(device.generation(), 1);
        assert!(matches!(
            device.begin_default_frame(),
            Err(GpuError::DeviceLost)
        ));
    }
}
