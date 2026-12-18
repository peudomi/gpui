use crate::{
    BufferDesc, Capabilities, ComputePipelineDesc, GpuError, IndexFormat, Limits, ReadFuture,
    RenderPassDesc, RenderPipelineDesc, SamplerDesc, ShaderSource, TextureData, TextureDesc,
    TextureRegion, Viewport,
    types::{MAX_COLOR_ATTACHMENTS, MAX_DISPATCH_GROUPS, TextureInfo},
};
use std::{marker::PhantomData, ops::Range, rc::Rc};

#[cfg(target_os = "windows")]
const BACKEND: &str = "the Direct3D 11 backend";
#[cfg(not(target_os = "windows"))]
const BACKEND: &str = "this platform";

fn unsupported<T>() -> Result<T, GpuError> {
    Err(GpuError::Unsupported(BACKEND))
}

#[derive(Clone)]
pub(crate) struct Device {
    #[cfg(target_os = "windows")]
    _device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    _not_send: PhantomData<Rc<()>>,
}

impl Device {
    #[cfg(feature = "gpui")]
    pub(crate) fn for_window(window: &gpui::Window) -> Result<Self, GpuError> {
        #[cfg(target_os = "windows")]
        if let Some(gpui::GpuContext::Direct3D11 { device }) = window.gpu_context() {
            return Self::from_raw(device);
        }
        let _ = window;
        Err(GpuError::NoContext)
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn from_raw(
        device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    ) -> Result<Self, GpuError> {
        Ok(Self {
            _device: device,
            _not_send: PhantomData,
        })
    }

    pub(crate) fn limits(&self) -> Limits {
        Limits {
            max_texture_dimension_2d: 16384,
            max_texture_array_layers: 2048,
            uniform_offset_alignment: 256,
            max_color_attachments: MAX_COLOR_ATTACHMENTS,
            max_dispatch_groups: MAX_DISPATCH_GROUPS,
        }
    }

    pub(crate) fn capabilities(&self) -> Capabilities {
        Capabilities {
            compute: false,
            transient_attachments: false,
            read_write_storage_textures: false,
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        0
    }

    pub(crate) fn create_texture(&self, _: &TextureDesc<'_>) -> Result<Texture, GpuError> {
        unsupported()
    }

    pub(crate) fn create_buffer(
        &self,
        _: &BufferDesc<'_>,
        _: Option<&[u8]>,
    ) -> Result<Buffer, GpuError> {
        unsupported()
    }

    pub(crate) fn create_sampler(&self, _: &SamplerDesc) -> Result<Sampler, GpuError> {
        unsupported()
    }

    pub(crate) fn create_shader(&self, _: &ShaderSource) -> Result<Shader, GpuError> {
        unsupported()
    }

    pub(crate) fn create_render_pipeline(
        &self,
        _: &RenderPipelineDesc<'_>,
    ) -> Result<RenderPipeline, GpuError> {
        unsupported()
    }

    pub(crate) fn create_compute_pipeline(
        &self,
        _: &ComputePipelineDesc<'_>,
    ) -> Result<ComputePipeline, GpuError> {
        unsupported()
    }

    #[cfg(feature = "gpui")]
    pub(crate) fn window_queue(&self, _: &gpui::Window) -> Result<Queue, GpuError> {
        unsupported()
    }

    pub(crate) fn begin_frame_on(&self, _: &Queue) -> Result<Frame<'_>, GpuError> {
        unsupported()
    }

    pub(crate) fn begin_default_frame(&self) -> Result<Frame<'_>, GpuError> {
        unsupported()
    }

    pub(crate) fn read_texture(&self, _: &Texture, _: TextureRegion) -> ReadFuture {
        ReadFuture::ready(unsupported())
    }

    pub(crate) fn read_texture_blocking(
        &self,
        _: &Texture,
        _: TextureRegion,
    ) -> Result<TextureData, GpuError> {
        unsupported()
    }
}

pub(crate) struct Texture {
    pub(crate) desc: TextureInfo,
}

impl Texture {
    #[cfg(feature = "gpui")]
    pub(crate) fn external(&self) -> Result<gpui::ExternalTexture, GpuError> {
        unsupported()
    }
}

#[derive(Clone)]
pub(crate) struct Queue;

pub(crate) struct Buffer {
    pub(crate) size: u64,
}

pub(crate) struct Sampler;

pub(crate) struct Shader;

pub(crate) struct RenderPipeline;

pub(crate) struct ComputePipeline;

pub(crate) struct Frame<'a>(PhantomData<&'a Device>);

impl Frame<'_> {
    pub(crate) fn write_buffer(&mut self, _: &Buffer, _: u64, _: &[u8]) -> Result<(), GpuError> {
        unsupported()
    }

    pub(crate) fn write_texture(
        &mut self,
        _: &Texture,
        _: TextureRegion,
        _: &[u8],
        _: usize,
    ) -> Result<(), GpuError> {
        unsupported()
    }

    pub(crate) fn copy_texture(
        &mut self,
        _: &Texture,
        _: TextureRegion,
        _: &Texture,
        _: TextureRegion,
    ) -> Result<(), GpuError> {
        unsupported()
    }

    pub(crate) fn generate_mips(&mut self, _: &Texture) -> Result<(), GpuError> {
        unsupported()
    }

    pub(crate) fn render_pass(
        &mut self,
        _: &RenderPassDesc<'_>,
    ) -> Result<RenderPass<'_>, GpuError> {
        unsupported()
    }

    pub(crate) fn queue_key(&self) -> usize {
        0
    }

    pub(crate) fn compute_pass(&mut self) -> Result<ComputePass<'_>, GpuError> {
        unsupported()
    }

    pub(crate) fn read_texture(&mut self, _: &Texture, _: TextureRegion) -> ReadFuture {
        ReadFuture::ready(unsupported())
    }

    pub(crate) fn submit(self) -> Result<(), GpuError> {
        unsupported()
    }
}

pub(crate) struct RenderPass<'a>(PhantomData<&'a mut ()>);

impl RenderPass<'_> {
    pub(crate) fn set_pipeline(&mut self, _: &RenderPipeline) -> Result<(), GpuError> {
        unsupported()
    }

    pub(crate) fn set_vertex_buffer(&mut self, _: u32, _: &Buffer, _: u64) -> Result<(), GpuError> {
        unsupported()
    }

    pub(crate) fn set_buffer(&mut self, _: u32, _: &Buffer, _: u64) -> Result<(), GpuError> {
        unsupported()
    }

    pub(crate) fn set_texture(&mut self, _: u32, _: &Texture) -> Result<(), GpuError> {
        unsupported()
    }

    pub(crate) fn set_sampler(&mut self, _: u32, _: &Sampler) -> Result<(), GpuError> {
        unsupported()
    }

    pub(crate) fn set_viewport(&mut self, _: Viewport) {}

    pub(crate) fn draw(&mut self, _: Range<u32>) -> Result<(), GpuError> {
        unsupported()
    }

    pub(crate) fn set_index_buffer(
        &mut self,
        _: &Buffer,
        _: u64,
        _: IndexFormat,
    ) -> Result<(), GpuError> {
        unsupported()
    }

    pub(crate) fn draw_indexed(&mut self, _: Range<u32>, _: i32) -> Result<(), GpuError> {
        unsupported()
    }
}

pub(crate) struct ComputePass<'a>(PhantomData<&'a mut ()>);

impl ComputePass<'_> {
    pub(crate) fn set_pipeline(&mut self, _: &ComputePipeline) -> Result<(), GpuError> {
        unsupported()
    }

    pub(crate) fn set_buffer(&mut self, _: u32, _: &Buffer, _: u64) -> Result<(), GpuError> {
        unsupported()
    }

    pub(crate) fn set_texture(&mut self, _: u32, _: &Texture) -> Result<(), GpuError> {
        unsupported()
    }

    pub(crate) fn set_sampler(&mut self, _: u32, _: &Sampler) -> Result<(), GpuError> {
        unsupported()
    }

    pub(crate) fn dispatch(&mut self, _: [u32; 3]) -> Result<(), GpuError> {
        unsupported()
    }
}
