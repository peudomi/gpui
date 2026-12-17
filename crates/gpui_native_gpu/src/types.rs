use crate::{Shader, Texture};

/// Why a GPU call failed.
#[derive(Clone, Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GpuError {
    /// An argument breaks a documented rule.
    #[error("{0}")]
    InvalidArgument(String),
    /// The resource was last used on another queue. Give each window its own resources.
    #[error("the resource was last used on another queue")]
    QueueMismatch,
    /// The window renders on another device.
    #[error("the window renders on another GPU device")]
    DeviceMismatch,
    /// The window's renderer exposes no GPU context.
    #[error("the window exposes no GPU context")]
    NoContext,
    /// The device was lost. Create the device and its resources again.
    #[error("the GPU device was lost")]
    DeviceLost,
    /// The work was dropped before it was submitted.
    #[error("the GPU work was dropped before it was submitted")]
    Dropped,
    /// The backend doesn't implement this yet.
    #[error("{0} is not supported on this backend yet")]
    Unsupported(&'static str),
    /// A shader failed to parse, translate or compile.
    #[error("shader {name}: {message}")]
    Shader {
        /// The shader's name.
        name: String,
        /// What went wrong.
        message: String,
    },
    /// The backend API reported an error.
    #[error("{0}")]
    Backend(String),
}

/// A size in texels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Extent {
    /// Width in texels.
    pub width: u32,
    /// Height in texels.
    pub height: u32,
}

impl Extent {
    /// A width and height.
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

/// Texel formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TextureFormat {
    /// 8-bit RGBA, normalized, no sRGB decoding.
    Rgba8Unorm,
    /// 8-bit BGRA, normalized, no sRGB decoding.
    Bgra8Unorm,
    /// One 32-bit float.
    R32Float,
    /// 16-bit float RGBA.
    Rgba16Float,
    /// 32-bit float RGBA.
    Rgba32Float,
    /// 32-bit float depth.
    Depth32Float,
}

impl TextureFormat {
    /// Bytes per texel.
    pub fn bytes_per_texel(self) -> usize {
        match self {
            Self::Rgba8Unorm | Self::Bgra8Unorm | Self::R32Float | Self::Depth32Float => 4,
            Self::Rgba16Float => 8,
            Self::Rgba32Float => 16,
        }
    }

    /// Whether this is a depth format.
    pub fn is_depth(self) -> bool {
        self == Self::Depth32Float
    }
}

bitflags::bitflags! {
    /// How a texture may be used.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct TextureUsage: u32 {
        /// Read by shaders, including `Window::paint_shader` after import.
        const SAMPLED = 1;
        /// Rendered into as a color or depth attachment.
        const RENDER_TARGET = 1 << 1;
        /// Read and written by shaders as a storage texture.
        const STORAGE = 1 << 2;
    }
}

/// How to create a texture.
#[derive(Clone, Copy, Debug)]
pub struct TextureDesc<'a> {
    /// A name for debuggers.
    pub label: Option<&'a str>,
    /// The size of mip level 0.
    pub size: Extent,
    /// The texel format.
    pub format: TextureFormat,
    /// Allowed uses.
    pub usage: TextureUsage,
    /// Mip levels, at least 1.
    pub mip_levels: u32,
    /// Array layers, at least 1. More than 1 makes a 2D array texture.
    pub array_layers: u32,
    /// Samples per texel: 1 or 4.
    pub sample_count: u32,
    /// An attachment whose contents never outlive a render pass. Uses no memory on
    /// devices with [`Capabilities::transient_attachments`].
    pub transient: bool,
}

impl<'a> TextureDesc<'a> {
    /// A single-sample 2D texture with one mip level.
    pub fn new(size: Extent, format: TextureFormat, usage: TextureUsage) -> Self {
        Self {
            label: None,
            size,
            format,
            usage,
            mip_levels: 1,
            array_layers: 1,
            sample_count: 1,
            transient: false,
        }
    }

    pub(crate) fn validate(
        &self,
        limits: &Limits,
        _capabilities: &Capabilities,
    ) -> Result<(), GpuError> {
        let max = limits.max_texture_dimension_2d;
        let invalid = |message: String| Err(GpuError::InvalidArgument(message));
        if self.size.width == 0
            || self.size.height == 0
            || self.size.width > max
            || self.size.height > max
        {
            return invalid(format!("texture size {:?} is outside 1..={max}", self.size));
        }
        if self.array_layers == 0 || self.array_layers > limits.max_texture_array_layers {
            return invalid(format!("{} array layers", self.array_layers));
        }
        let max_mips = 32 - self.size.width.max(self.size.height).leading_zeros();
        if self.mip_levels == 0 || self.mip_levels > max_mips {
            return invalid(format!(
                "{} mip levels for {:?}",
                self.mip_levels, self.size
            ));
        }
        if !matches!(self.sample_count, 1 | 4) {
            return invalid(format!("{} samples", self.sample_count));
        }
        if self.sample_count > 1
            && (self.mip_levels > 1
                || self.array_layers > 1
                || !self.usage.contains(TextureUsage::RENDER_TARGET))
        {
            return invalid("multisampled textures are single-level render targets".into());
        }
        if self.transient
            && (self.usage != TextureUsage::RENDER_TARGET
                || self.mip_levels > 1
                || self.array_layers > 1)
        {
            return invalid("transient textures are single-level render targets only".into());
        }
        if self.usage.contains(TextureUsage::STORAGE)
            && (self.format.is_depth()
                || self.format == TextureFormat::Bgra8Unorm
                || self.sample_count > 1)
        {
            return invalid(format!(
                "{:?} textures with {} samples can't be storage textures",
                self.format, self.sample_count
            ));
        }
        Ok(())
    }
}

bitflags::bitflags! {
    /// How a buffer may be used.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct BufferUsage: u32 {
        /// Vertex data.
        const VERTEX = 1;
        /// A uniform buffer.
        const UNIFORM = 1 << 1;
        /// A storage buffer.
        const STORAGE = 1 << 2;
        /// Indices of an indexed draw.
        const INDEX = 1 << 3;
    }
}

/// The type of each index in an index buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IndexFormat {
    /// 16-bit unsigned indices.
    Uint16,
    /// 32-bit unsigned indices.
    Uint32,
}

impl IndexFormat {
    /// Bytes per index.
    pub fn size(self) -> u64 {
        match self {
            Self::Uint16 => 2,
            Self::Uint32 => 4,
        }
    }
}

/// How to create a buffer.
#[derive(Clone, Copy, Debug)]
pub struct BufferDesc<'a> {
    /// A name for debuggers.
    pub label: Option<&'a str>,
    /// Size in bytes.
    pub size: u64,
    /// Allowed uses.
    pub usage: BufferUsage,
}

/// Texel filtering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FilterMode {
    /// The nearest texel.
    #[default]
    Nearest,
    /// Linear interpolation.
    Linear,
}

/// What lies outside texture coordinates 0 to 1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AddressMode {
    /// The edge texel.
    #[default]
    ClampToEdge,
    /// The texture repeats.
    Repeat,
}

/// How to create a sampler.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SamplerDesc {
    /// Filter when magnifying.
    pub mag_filter: FilterMode,
    /// Filter when minifying.
    pub min_filter: FilterMode,
    /// Filter between mip levels, or `None` to read level 0 only.
    pub mip_filter: Option<FilterMode>,
    /// Addressing for both axes.
    pub address_mode: AddressMode,
}

/// Vertex attribute formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum VertexFormat {
    /// `f32`.
    Float32,
    /// `vec2<f32>`.
    Float32x2,
    /// `vec3<f32>`.
    Float32x3,
    /// `vec4<f32>`.
    Float32x4,
    /// `u32`.
    Uint32,
}

/// One attribute of a vertex buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VertexAttribute {
    /// The WGSL `@location`.
    pub location: u32,
    /// Its format.
    pub format: VertexFormat,
    /// Its offset within a vertex.
    pub offset: u32,
}

/// The layout of one vertex buffer.
#[derive(Clone, Copy, Debug)]
pub struct VertexBufferLayout<'a> {
    /// Bytes from one vertex to the next.
    pub stride: u32,
    /// The attributes it feeds.
    pub attributes: &'a [VertexAttribute],
}

/// How vertices form primitives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Topology {
    /// Every three vertices form a triangle.
    #[default]
    TriangleList,
    /// Each vertex after the second forms a triangle with the two before it.
    TriangleStrip,
}

/// Which faces are skipped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CullMode {
    /// None.
    #[default]
    None,
    /// Front faces.
    Front,
    /// Back faces.
    Back,
}

/// The winding of front faces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FrontFace {
    /// Counter-clockwise.
    #[default]
    Ccw,
    /// Clockwise.
    Cw,
}

/// Blend factors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BlendFactor {
    /// 0.
    Zero,
    /// 1.
    One,
    /// Source alpha.
    SrcAlpha,
    /// 1 - source alpha.
    OneMinusSrcAlpha,
    /// Destination alpha.
    DstAlpha,
    /// 1 - destination alpha.
    OneMinusDstAlpha,
}

/// Blend operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BlendOp {
    /// source + destination.
    Add,
    /// source - destination.
    Subtract,
    /// The larger value.
    Max,
}

/// How one set of channels blends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlendComponent {
    /// The source factor.
    pub src: BlendFactor,
    /// The destination factor.
    pub dst: BlendFactor,
    /// The operation.
    pub op: BlendOp,
}

/// Color and alpha blending.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlendState {
    /// RGB.
    pub color: BlendComponent,
    /// Alpha.
    pub alpha: BlendComponent,
}

impl BlendState {
    /// Source over destination, straight alpha.
    pub const ALPHA_BLENDING: Self = Self {
        color: BlendComponent {
            src: BlendFactor::SrcAlpha,
            dst: BlendFactor::OneMinusSrcAlpha,
            op: BlendOp::Add,
        },
        alpha: BlendComponent {
            src: BlendFactor::One,
            dst: BlendFactor::OneMinusSrcAlpha,
            op: BlendOp::Add,
        },
    };

    /// Source over destination, premultiplied alpha.
    pub const PREMULTIPLIED_ALPHA_BLENDING: Self = Self {
        color: BlendComponent {
            src: BlendFactor::One,
            dst: BlendFactor::OneMinusSrcAlpha,
            op: BlendOp::Add,
        },
        alpha: BlendComponent {
            src: BlendFactor::One,
            dst: BlendFactor::OneMinusSrcAlpha,
            op: BlendOp::Add,
        },
    };
}

/// One color output of a pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColorTarget {
    /// The attachment's format.
    pub format: TextureFormat,
    /// Blending, or `None` to replace.
    pub blend: Option<BlendState>,
}

/// Depth comparisons.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CompareFunction {
    /// Always passes.
    Always,
    /// Passes when nearer.
    #[default]
    Less,
    /// Passes when nearer or equal.
    LessEqual,
    /// Passes when farther.
    Greater,
    /// Passes when farther or equal.
    GreaterEqual,
}

/// Depth testing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DepthState {
    /// The attachment's format.
    pub format: TextureFormat,
    /// Whether passing fragments write depth.
    pub write: bool,
    /// The test.
    pub compare: CompareFunction,
}

/// How to create a render pipeline.
#[derive(Clone, Copy)]
pub struct RenderPipelineDesc<'a> {
    /// A name for debuggers.
    pub label: Option<&'a str>,
    /// The shader holding both entry points.
    pub shader: &'a Shader,
    /// The WGSL `@vertex` function.
    pub vertex_entry: &'a str,
    /// The WGSL `@fragment` function.
    pub fragment_entry: &'a str,
    /// Vertex buffer layouts, by slot.
    pub vertex_buffers: &'a [VertexBufferLayout<'a>],
    /// Primitive assembly.
    pub topology: Topology,
    /// Face culling.
    pub cull_mode: CullMode,
    /// Front face winding.
    pub front_face: FrontFace,
    /// Color outputs, by `@location`.
    pub color_targets: &'a [ColorTarget],
    /// Depth testing, if the pass has depth.
    pub depth: Option<DepthState>,
    /// Samples per texel of the attachments.
    pub sample_count: u32,
}

/// A compute pipeline running one `@compute` entry point.
#[derive(Clone, Copy)]
pub struct ComputePipelineDesc<'a> {
    /// A name for debuggers.
    pub label: Option<&'a str>,
    /// The shader holding the entry point.
    pub shader: &'a Shader,
    /// The WGSL `@compute` function. Its `@workgroup_size` must be constant.
    pub entry: &'a str,
}

/// What a pass does with an attachment's previous contents.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LoadOp<T> {
    /// Fill with a value.
    Clear(T),
    /// Keep them.
    Load,
    /// Undefined; every texel will be drawn.
    DontCare,
}

/// What a pass does with an attachment's contents at its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreOp {
    /// Keep them.
    Store,
    /// Discard them. A multisampled attachment is still resolved.
    Discard,
}

/// A color attachment of a render pass.
#[derive(Clone, Copy)]
pub struct ColorAttachment<'a> {
    /// The texture drawn into.
    pub texture: &'a Texture,
    /// Where a multisampled texture resolves to.
    pub resolve: Option<&'a Texture>,
    /// The load action, clearing to RGBA.
    pub load: LoadOp<[f64; 4]>,
    /// The store action.
    pub store: StoreOp,
}

/// The depth attachment of a render pass.
#[derive(Clone, Copy)]
pub struct DepthAttachment<'a> {
    /// The depth texture.
    pub texture: &'a Texture,
    /// The load action.
    pub load: LoadOp<f32>,
    /// The store action.
    pub store: StoreOp,
}

/// The attachments of a render pass.
#[derive(Clone, Copy)]
pub struct RenderPassDesc<'a> {
    /// Color attachments, by `@location`.
    pub color: &'a [ColorAttachment<'a>],
    /// The depth attachment.
    pub depth: Option<DepthAttachment<'a>>,
}

impl RenderPassDesc<'_> {
    pub(crate) fn validate(&self) -> Result<(), GpuError> {
        let invalid = |message: &str| Err(GpuError::InvalidArgument(message.into()));
        let Some(first) = self
            .color
            .first()
            .map(|attachment| attachment.texture)
            .or(self.depth.map(|depth| depth.texture))
        else {
            return invalid("a render pass needs an attachment");
        };
        if self.color.len() > MAX_COLOR_ATTACHMENTS as usize {
            return invalid("too many color attachments");
        }
        let (size, samples) = (first.size(), first.sample_count());
        for attachment in self.color {
            let texture = attachment.texture;
            if texture.size() != size || texture.sample_count() != samples {
                return invalid("attachments differ in size or sample count");
            }
            if texture.format().is_depth()
                || !texture.0.desc.usage.contains(TextureUsage::RENDER_TARGET)
            {
                return invalid("color attachments must be color render targets");
            }
            if texture.0.desc.transient
                && (attachment.load == LoadOp::Load || attachment.store == StoreOp::Store)
            {
                return invalid("transient attachments can't be loaded or stored");
            }
            match attachment.resolve {
                Some(resolve) => {
                    if samples == 1
                        || resolve.sample_count() != 1
                        || resolve.size() != size
                        || resolve.format() != texture.format()
                    {
                        return invalid(
                            "resolve targets match a multisampled attachment's size and format",
                        );
                    }
                }
                None if samples > 1 && attachment.store == StoreOp::Discard => {
                    return invalid("a discarded multisampled attachment needs a resolve target");
                }
                None => {}
            }
        }
        if let Some(depth) = &self.depth {
            let texture = depth.texture;
            if !texture.format().is_depth()
                || texture.size() != size
                || texture.sample_count() != samples
            {
                return invalid(
                    "the depth attachment must be a depth texture matching the color attachments",
                );
            }
            if texture.0.desc.transient
                && (depth.load == LoadOp::Load || depth.store == StoreOp::Store)
            {
                return invalid("transient attachments can't be loaded or stored");
            }
        }
        Ok(())
    }
}

/// Part of one mip level and array layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextureRegion {
    /// Mip level.
    pub mip: u32,
    /// Array layer.
    pub layer: u32,
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

impl TextureRegion {
    /// All of mip level 0, layer 0.
    pub fn whole(texture: &Texture) -> Self {
        let size = texture.size();
        Self {
            width: size.width,
            height: size.height,
            ..Default::default()
        }
    }

    pub(crate) fn validate(&self, texture: &Texture) -> Result<(), GpuError> {
        let size = texture.size();
        let level = |extent: u32| (extent >> self.mip).max(1);
        let fits = self.mip < texture.mip_levels()
            && self.layer < texture.array_layers()
            && self.width > 0
            && self.height > 0
            && self
                .x
                .checked_add(self.width)
                .is_some_and(|end| end <= level(size.width))
            && self
                .y
                .checked_add(self.height)
                .is_some_and(|end| end <= level(size.height));
        if !fits {
            return Err(GpuError::InvalidArgument(format!(
                "region {self:?} is outside the texture"
            )));
        }
        if texture.sample_count() > 1 || texture.0.desc.transient {
            return Err(GpuError::InvalidArgument(
                "multisampled and transient textures can't be copied".into(),
            ));
        }
        Ok(())
    }
}

/// Texels read back to the CPU: rows packed, top to bottom, in the texture's format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextureData {
    /// Width in texels.
    pub width: u32,
    /// Height in texels.
    pub height: u32,
    /// Format of `bytes`.
    pub format: TextureFormat,
    /// `width * format.bytes_per_texel()` bytes per row.
    pub bytes: Vec<u8>,
}

/// A drawing rectangle in attachment pixels, with depth range.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
    /// Depth range start.
    pub min_depth: f32,
    /// Depth range end.
    pub max_depth: f32,
}

pub(crate) const MAX_COLOR_ATTACHMENTS: u32 = 4;
pub(crate) const MAX_DISPATCH_GROUPS: u32 = 65535;

/// Device limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Largest texture width or height.
    pub max_texture_dimension_2d: u32,
    /// Most array layers.
    pub max_texture_array_layers: u32,
    /// Required alignment of uniform buffer offsets.
    pub uniform_offset_alignment: u64,
    /// Most color attachments.
    pub max_color_attachments: u32,
    /// Most workgroups along each axis of one dispatch.
    pub max_dispatch_groups: u32,
}

/// Optional device features.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// Compute pipelines.
    pub compute: bool,
    /// Transient attachments take no memory.
    pub transient_attachments: bool,
    /// Shaders can both read and write storage textures of every storage format. `R32Float`
    /// alone may be read-write without it.
    pub read_write_storage_textures: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TextureInfo {
    pub(crate) size: Extent,
    pub(crate) format: TextureFormat,
    pub(crate) usage: TextureUsage,
    pub(crate) mip_levels: u32,
    pub(crate) array_layers: u32,
    pub(crate) sample_count: u32,
    pub(crate) transient: bool,
}

impl From<&TextureDesc<'_>> for TextureInfo {
    fn from(desc: &TextureDesc<'_>) -> Self {
        Self {
            size: desc.size,
            format: desc.format,
            usage: desc.usage,
            mip_levels: desc.mip_levels,
            array_layers: desc.array_layers,
            sample_count: desc.sample_count,
            transient: desc.transient,
        }
    }
}
