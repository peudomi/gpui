use crate::{Bounds, ContentMask, DevicePixels, DrawOrder, Primitive, ScaledPixels, Size};
use anyhow::Result;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2::{rc::Retained, runtime::ProtocolObject};
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2_metal::{MTLCommandQueue, MTLDevice, MTLTexture};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};

/// The most textures one shader quad can read.
pub const MAX_SHADER_TEXTURES: usize = 4;

/// The largest parameter block one shader quad can receive, in bytes.
pub const MAX_SHADER_PARAMS: usize = 256;

/// A WGSL fragment program that [`crate::Window::paint_shader`] runs over a rectangle.
///
/// The source defines `fn shade(input: ShadeInput) -> vec4<f32>` returning straight alpha,
/// and optionally `struct ShaderParams`. It reads `params` and the textures `t0`..`t3`
/// with `textureLoad`. Each renderer compiles a program once per window.
#[derive(Clone, Debug)]
pub struct ShaderProgram {
    id: u64,
    source: Arc<str>,
}

impl ShaderProgram {
    /// Creates a program from WGSL source.
    pub fn new(source: impl Into<Arc<str>>) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            source: source.into(),
        }
    }

    /// Identifies this program for renderer-side caches.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The WGSL source given to [`Self::new`].
    pub fn source(&self) -> &str {
        &self.source
    }
}

/// A texture created with [`crate::Window::create_texture`] or registered with
/// [`crate::Window::import_texture`]. Ids are unique across all windows.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct TextureId(pub u64);

impl TextureId {
    #[doc(hidden)]
    pub fn allocate() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        Self(NEXT_ID.fetch_add(1, Ordering::Relaxed))
    }
}

/// The GPU device and queue a window renders with, from [`crate::Window::gpu_context`].
///
/// Work committed to this queue during paint runs before the frame that paint produces.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum GpuContext {
    /// The window's Metal device and command queue.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    Metal {
        /// The device every window on this GPU shares.
        device: Retained<ProtocolObject<dyn MTLDevice>>,
        /// This window's queue.
        queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    },
    /// The Direct3D 11 device all windows share.
    #[cfg(target_os = "windows")]
    Direct3D11 {
        /// The device. Its immediate context belongs to the renderer.
        device: ID3D11Device,
    },
}

/// A texture made on a window's [`GpuContext`] device, for [`crate::Window::import_texture`].
///
/// It must be a single-sample 2D texture the shader can read, in a format that is neither
/// depth nor sRGB-encoded.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum ExternalTexture {
    /// A Metal texture from the [`GpuContext::Metal`] device.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    Metal(Retained<ProtocolObject<dyn MTLTexture>>),
    /// A Direct3D 11 texture from the [`GpuContext::Direct3D11`] device.
    #[cfg(target_os = "windows")]
    Direct3D11(ID3D11Texture2D),
}

/// Pixel layouts available to application textures.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum TextureFormat {
    /// 8-bit BGRA, read as normalized floats without sRGB decoding.
    Bgra8Unorm,
    /// 16-bit RGBA, read as normalized floats.
    Rgba16Unorm,
}

impl TextureFormat {
    /// Bytes per pixel.
    pub fn bytes_per_pixel(self) -> usize {
        match self {
            TextureFormat::Bgra8Unorm => 4,
            TextureFormat::Rgba16Unorm => 8,
        }
    }
}

/// Renderer-side storage for application textures, one per window.
pub trait PlatformTextures {
    /// Creates a texture of the given size and format.
    fn create(&self, size: Size<DevicePixels>, format: TextureFormat) -> Result<TextureId>;

    /// Replaces `rect` with `bytes`, whose rows are `bytes_per_row` apart. The new contents
    /// are visible to the next frame drawn.
    fn update(
        &self,
        id: TextureId,
        rect: Bounds<DevicePixels>,
        bytes: &[u8],
        bytes_per_row: usize,
    ) -> Result<()>;

    /// Releases a texture after the next frame is drawn. Frames already submitted keep it
    /// alive until they finish.
    fn remove(&self, id: TextureId);

    /// Changes whenever all textures were lost and must be created and uploaded again.
    fn generation(&self) -> u64;

    /// The device and queue these textures live on.
    fn gpu_context(&self) -> Option<GpuContext> {
        None
    }

    /// Registers a texture made on [`Self::gpu_context`]'s device. Only its owner writes it.
    fn import(&self, texture: ExternalTexture) -> Result<TextureId> {
        drop(texture);
        anyhow::bail!("this renderer can't import textures")
    }
}

#[derive(Clone, Debug)]
#[expect(missing_docs)]
pub struct PaintShader {
    pub order: DrawOrder,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub opacity: f32,
    pub program: ShaderProgram,
    pub params: Arc<[u8]>,
    pub textures: [Option<TextureId>; MAX_SHADER_TEXTURES],
}

impl From<PaintShader> for Primitive {
    fn from(shader: PaintShader) -> Self {
        Primitive::Shader(shader)
    }
}
