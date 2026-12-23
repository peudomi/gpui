use std::{cell::RefCell, ffi::CString, mem, ptr, rc::Rc, slice};

use anyhow::{Context as _, Result, anyhow};
use gpui::{
    Bounds, DevicePixels, ExternalTexture, GpuContext, MAX_SHADER_PARAMS, MAX_SHADER_TEXTURES,
    PaintShader, PlatformTextures, Size, TextureFormat, TextureId,
};
use gpui_shader::{ShaderModule, ShaderQuadInstance, hlsl};
use gpui_util::collections::FxHashMap;
use windows::{
    Win32::Graphics::{
        Direct3D::{
            D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
            Fxc::{D3DCOMPILE_IEEE_STRICTNESS, D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile},
            ID3DBlob,
        },
        Direct3D11::*,
        Dxgi::Common::{
            DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_UNORM, DXGI_FORMAT_R32_FLOAT,
            DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_SAMPLE_DESC,
        },
    },
    core::{Interface, PCSTR},
};

const MAX_TEXTURE_DIMENSION: i32 = D3D11_REQ_TEXTURE2D_U_OR_V_DIMENSION as i32;
const INSTANCE_BUFFER_SIZE: usize = mem::size_of::<ShaderQuadInstance>().next_multiple_of(16);

pub(crate) struct DirectXTextures(RefCell<TexturesState>);

struct TexturesState {
    device: ID3D11Device,
    device_context: ID3D11DeviceContext,
    generation: u64,
    textures: FxHashMap<TextureId, Texture>,
    pending_removals: Vec<TextureId>,
}

struct Texture {
    texture: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    size: Size<DevicePixels>,
    format: Option<TextureFormat>,
}

impl DirectXTextures {
    fn new(device: &ID3D11Device, device_context: &ID3D11DeviceContext) -> Self {
        Self(RefCell::new(TexturesState {
            device: device.clone(),
            device_context: device_context.clone(),
            generation: 0,
            textures: FxHashMap::default(),
            pending_removals: Vec::new(),
        }))
    }

    pub(crate) fn release_removed(&self) {
        let mut state = self.0.borrow_mut();
        let removals = mem::take(&mut state.pending_removals);
        for id in removals {
            state.textures.remove(&id);
        }
    }

    fn handle_device_lost(&self, device: &ID3D11Device, device_context: &ID3D11DeviceContext) {
        let mut state = self.0.borrow_mut();
        state.device = device.clone();
        state.device_context = device_context.clone();
        state.textures.clear();
        state.pending_removals.clear();
        state.generation += 1;
    }

    fn view(&self, id: TextureId) -> Option<ID3D11ShaderResourceView> {
        self.0
            .borrow()
            .textures
            .get(&id)
            .map(|texture| texture.view.clone())
    }
}

impl PlatformTextures for DirectXTextures {
    fn create(&self, size: Size<DevicePixels>, format: TextureFormat) -> Result<TextureId> {
        anyhow::ensure!(
            size.width.0 > 0
                && size.height.0 > 0
                && size.width.0 <= MAX_TEXTURE_DIMENSION
                && size.height.0 <= MAX_TEXTURE_DIMENSION,
            "texture size {size:?} is outside 1..={MAX_TEXTURE_DIMENSION}"
        );
        let mut state = self.0.borrow_mut();
        let (texture, view) = create_texture(
            &state.device,
            size.width.0 as u32,
            size.height.0 as u32,
            dxgi_format(format),
            None,
        )
        .context("allocating shader texture")?;
        let id = TextureId::allocate();
        state.textures.insert(
            id,
            Texture {
                texture,
                view,
                size,
                format: Some(format),
            },
        );
        Ok(id)
    }

    fn update(
        &self,
        id: TextureId,
        rect: Bounds<DevicePixels>,
        bytes: &[u8],
        bytes_per_row: usize,
    ) -> Result<()> {
        let state = self.0.borrow();
        let texture = state
            .textures
            .get(&id)
            .with_context(|| format!("unknown texture {id:?}"))?;
        anyhow::ensure!(
            rect.origin.x.0 >= 0
                && rect.origin.y.0 >= 0
                && rect.size.width.0 >= 0
                && rect.size.height.0 >= 0
                && rect.origin.x.0 + rect.size.width.0 <= texture.size.width.0
                && rect.origin.y.0 + rect.size.height.0 <= texture.size.height.0,
            "update rect {rect:?} is outside texture of size {:?}",
            texture.size
        );
        let format = texture
            .format
            .context("imported textures are written only by their owner")?;
        let row_len = rect.size.width.0 as usize * format.bytes_per_pixel();
        let height = rect.size.height.0 as usize;
        if row_len == 0 || height == 0 {
            return Ok(());
        }
        anyhow::ensure!(
            bytes_per_row >= row_len,
            "bytes_per_row {bytes_per_row} is less than one row of {row_len} bytes"
        );
        let required = bytes_per_row * (height - 1) + row_len;
        anyhow::ensure!(
            bytes.len() >= required,
            "{} bytes given, the rect needs {required}",
            bytes.len()
        );
        let destination = D3D11_BOX {
            left: rect.origin.x.0 as u32,
            top: rect.origin.y.0 as u32,
            front: 0,
            right: (rect.origin.x.0 + rect.size.width.0) as u32,
            bottom: (rect.origin.y.0 + rect.size.height.0) as u32,
            back: 1,
        };
        // SAFETY: The box lies within the texture and `bytes` holds `height` rows of
        // `bytes_per_row`, the last one at least `row_len` long, as checked above.
        unsafe {
            state.device_context.UpdateSubresource(
                &texture.texture,
                0,
                Some(&destination),
                bytes.as_ptr().cast(),
                bytes_per_row as u32,
                0,
            );
        }
        Ok(())
    }

    fn remove(&self, id: TextureId) {
        self.0.borrow_mut().pending_removals.push(id);
    }

    fn generation(&self) -> u64 {
        self.0.borrow().generation
    }

    fn gpu_context(&self) -> Option<GpuContext> {
        Some(GpuContext::Direct3D11 {
            device: self.0.borrow_mut().device.clone(),
        })
    }

    fn import(&self, texture: ExternalTexture) -> Result<TextureId> {
        let ExternalTexture::Direct3D11(texture) = texture else {
            anyhow::bail!("only Direct3D 11 textures can be imported here");
        };
        let mut state = self.0.borrow_mut();
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` is a valid out pointer for the texture's description.
        let owner = unsafe {
            texture.GetDesc(&mut desc);
            texture.GetDevice()?
        };
        anyhow::ensure!(
            owner.as_raw() == state.device.as_raw(),
            "the texture belongs to another Direct3D 11 device"
        );
        anyhow::ensure!(desc.ArraySize == 1, "texture arrays can't be imported");
        anyhow::ensure!(
            desc.SampleDesc.Count == 1,
            "multisampled textures can't be imported; resolve them first"
        );
        anyhow::ensure!(
            desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 != 0,
            "imported textures need the shader resource bind flag"
        );
        anyhow::ensure!(
            IMPORTABLE_FORMATS.contains(&desc.Format),
            "format {:?} can't be imported",
            desc.Format
        );
        let mut view = None;
        // SAFETY: The texture lives on `state.device` and was created with a shader resource binding.
        unsafe {
            state
                .device
                .CreateShaderResourceView(&texture, None, Some(&mut view))?;
        }
        let id = TextureId::allocate();
        state.textures.insert(
            id,
            Texture {
                texture,
                view: view.context("texture view missing")?,
                size: Size {
                    width: DevicePixels(desc.Width as i32),
                    height: DevicePixels(desc.Height as i32),
                },
                format: None,
            },
        );
        Ok(id)
    }
}

const IMPORTABLE_FORMATS: [DXGI_FORMAT; 6] = [
    DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R16G16B16A16_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_FORMAT_R32G32B32A32_FLOAT,
    DXGI_FORMAT_R32_FLOAT,
];

fn dxgi_format(format: TextureFormat) -> DXGI_FORMAT {
    match format {
        TextureFormat::Bgra8Unorm => DXGI_FORMAT_B8G8R8A8_UNORM,
        TextureFormat::Rgba16Unorm => DXGI_FORMAT_R16G16B16A16_UNORM,
    }
}

fn create_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    initial: Option<&D3D11_SUBRESOURCE_DATA>,
) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    let mut view = None;
    // SAFETY: When given, `initial` covers every row of the texture.
    unsafe {
        device.CreateTexture2D(&desc, initial.map(ptr::from_ref), Some(&mut texture))?;
        let texture = texture.as_ref().context("texture missing")?;
        device.CreateShaderResourceView(texture, None, Some(&mut view))?;
    }
    Ok((
        texture.context("texture missing")?,
        view.context("texture view missing")?,
    ))
}

struct Pipeline {
    vertex: ID3D11VertexShader,
    fragment: ID3D11PixelShader,
    params_size: usize,
}

struct DeviceObjects {
    instance_buffer: ID3D11Buffer,
    params_buffer: ID3D11Buffer,
    blend_state: ID3D11BlendState,
    empty_view: ID3D11ShaderResourceView,
}

pub(crate) struct ShaderQuads {
    textures: Rc<DirectXTextures>,
    supported: bool,
    objects: DeviceObjects,
    pipelines: FxHashMap<u64, Option<Pipeline>>,
    reported_params: FxHashMap<u64, usize>,
}

impl ShaderQuads {
    pub(crate) fn new(device: &ID3D11Device, device_context: &ID3D11DeviceContext) -> Result<Self> {
        Ok(Self {
            textures: Rc::new(DirectXTextures::new(device, device_context)),
            supported: is_supported(device),
            objects: DeviceObjects::new(device)?,
            pipelines: FxHashMap::default(),
            reported_params: FxHashMap::default(),
        })
    }

    pub(crate) fn release_removed_textures(&self) {
        self.textures.release_removed();
    }

    pub(crate) fn textures(&self) -> Option<Rc<dyn PlatformTextures>> {
        self.supported
            .then(|| self.textures.clone() as Rc<dyn PlatformTextures>)
    }

    pub(crate) fn handle_device_lost(
        &mut self,
        device: &ID3D11Device,
        device_context: &ID3D11DeviceContext,
    ) -> Result<()> {
        self.textures.handle_device_lost(device, device_context);
        self.supported = is_supported(device);
        self.objects = DeviceObjects::new(device)?;
        self.pipelines.clear();
        Ok(())
    }

    pub(crate) fn draw(
        &mut self,
        shaders: &[PaintShader],
        device: &ID3D11Device,
        device_context: &ID3D11DeviceContext,
        viewport_size: [f32; 2],
    ) -> Result<()> {
        if !self.supported || shaders.is_empty() {
            return Ok(());
        }
        let objects = &self.objects;
        // SAFETY: Every bound object is alive for the call and the slots match the
        // registers in `gpui_shader::hlsl`.
        unsafe {
            device_context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            device_context.OMSetBlendState(&objects.blend_state, None, 0xFFFFFFFF);
            device_context.VSSetConstantBuffers(
                hlsl::INSTANCE_REGISTER,
                Some(slice::from_ref(&Some(objects.instance_buffer.clone()))),
            );
            device_context.PSSetConstantBuffers(
                hlsl::INSTANCE_REGISTER,
                Some(&[
                    Some(objects.instance_buffer.clone()),
                    Some(objects.params_buffer.clone()),
                ]),
            );
        }
        for shader in shaders {
            let program = &shader.program;
            let pipeline = self.pipelines.entry(program.id()).or_insert_with(|| {
                build_pipeline(device, program.source())
                    .map_err(|error| log::error!("compiling shader quad: {error:#}"))
                    .ok()
            });
            let Some(pipeline) = pipeline else {
                continue;
            };
            if shader.params.len() != pipeline.params_size {
                if self
                    .reported_params
                    .insert(program.id(), shader.params.len())
                    != Some(shader.params.len())
                {
                    log::error!(
                        "shader quad params are {} bytes, its ShaderParams is {}",
                        shader.params.len(),
                        pipeline.params_size
                    );
                }
                continue;
            }

            let instance = instance(shader, viewport_size);
            write_buffer(
                device_context,
                &objects.instance_buffer,
                // SAFETY: `ShaderQuadInstance` is `repr(C)` and made only of `f32`s.
                unsafe {
                    slice::from_raw_parts(
                        ptr::from_ref(&instance).cast::<u8>(),
                        mem::size_of_val(&instance),
                    )
                },
            )?;
            write_buffer(device_context, &objects.params_buffer, &shader.params)?;
            let views: [Option<ID3D11ShaderResourceView>; MAX_SHADER_TEXTURES] =
                std::array::from_fn(|index| {
                    Some(
                        shader.textures[index]
                            .and_then(|id| self.textures.view(id))
                            .unwrap_or_else(|| objects.empty_view.clone()),
                    )
                });
            // SAFETY: The shaders, buffers and views stay alive until the draw is recorded.
            unsafe {
                device_context.VSSetShader(&pipeline.vertex, None);
                device_context.PSSetShader(&pipeline.fragment, None);
                device_context.PSSetShaderResources(hlsl::FIRST_TEXTURE_REGISTER, Some(&views));
                device_context.Draw(4, 0);
            }
        }
        // SAFETY: Unbinding releases the context's references to the application textures.
        unsafe {
            let none: [Option<ID3D11ShaderResourceView>; MAX_SHADER_TEXTURES] = Default::default();
            device_context.PSSetShaderResources(hlsl::FIRST_TEXTURE_REGISTER, Some(&none));
        }
        Ok(())
    }
}

fn is_supported(device: &ID3D11Device) -> bool {
    let supported = unsafe { device.GetFeatureLevel() }.0 >= D3D_FEATURE_LEVEL_11_0.0;
    if !supported {
        log::warn!("shader quads need Direct3D feature level 11_0");
    }
    supported
}

fn instance(shader: &PaintShader, viewport_size: [f32; 2]) -> ShaderQuadInstance {
    let mask = &shader.content_mask;
    ShaderQuadInstance {
        viewport_size,
        opacity: shader.opacity,
        pad: 0.,
        bounds: [
            shader.bounds.origin.x.0,
            shader.bounds.origin.y.0,
            shader.bounds.size.width.0,
            shader.bounds.size.height.0,
        ],
        content_mask_bounds: [
            mask.bounds.origin.x.0,
            mask.bounds.origin.y.0,
            mask.bounds.size.width.0,
            mask.bounds.size.height.0,
        ],
        content_mask_corner_radii: [
            mask.corner_radii.top_left.0,
            mask.corner_radii.top_right.0,
            mask.corner_radii.bottom_right.0,
            mask.corner_radii.bottom_left.0,
        ],
        content_mask_corner_smoothing: mask.corner_smoothing,
        content_mask_pad: 0.,
    }
}

impl DeviceObjects {
    fn new(device: &ID3D11Device) -> Result<Self> {
        let blend_state = {
            let mut desc = D3D11_BLEND_DESC::default();
            desc.RenderTarget[0].BlendEnable = true.into();
            desc.RenderTarget[0].BlendOp = D3D11_BLEND_OP_ADD;
            desc.RenderTarget[0].BlendOpAlpha = D3D11_BLEND_OP_ADD;
            desc.RenderTarget[0].SrcBlend = D3D11_BLEND_SRC_ALPHA;
            desc.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_ONE;
            desc.RenderTarget[0].DestBlend = D3D11_BLEND_INV_SRC_ALPHA;
            desc.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_INV_SRC_ALPHA;
            desc.RenderTarget[0].RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
            let mut state = None;
            unsafe { device.CreateBlendState(&desc, Some(&mut state))? };
            state.context("blend state missing")?
        };
        let zero = [0u8; 4];
        let (_, empty_view) = create_texture(
            device,
            1,
            1,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            Some(&D3D11_SUBRESOURCE_DATA {
                pSysMem: zero.as_ptr().cast(),
                SysMemPitch: 4,
                SysMemSlicePitch: 0,
            }),
        )
        .context("allocating empty shader texture")?;
        Ok(Self {
            instance_buffer: create_constant_buffer(device, INSTANCE_BUFFER_SIZE)?,
            params_buffer: create_constant_buffer(device, MAX_SHADER_PARAMS)?,
            blend_state,
            empty_view,
        })
    }
}

fn create_constant_buffer(device: &ID3D11Device, size: usize) -> Result<ID3D11Buffer> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: size as u32,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut buffer = None;
    unsafe { device.CreateBuffer(&desc, None, Some(&mut buffer))? };
    buffer.context("constant buffer missing")
}

fn write_buffer(
    device_context: &ID3D11DeviceContext,
    buffer: &ID3D11Buffer,
    bytes: &[u8],
) -> Result<()> {
    // SAFETY: Both constant buffers are at least as large as any slice written to them:
    // instance records are fixed-size and params are capped at `MAX_SHADER_PARAMS`.
    unsafe {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        device_context.Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
        ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.pData.cast(), bytes.len());
        device_context.Unmap(buffer, 0);
    }
    Ok(())
}

fn build_pipeline(device: &ID3D11Device, source: &str) -> Result<Pipeline> {
    let module = ShaderModule::new(source)?;
    let params_size = module.params_size() as usize;
    anyhow::ensure!(
        params_size <= MAX_SHADER_PARAMS,
        "ShaderParams is {params_size} bytes, above the maximum of {MAX_SHADER_PARAMS}"
    );
    let hlsl = module.to_hlsl()?;
    let vertex_blob = compile(&hlsl.source, &hlsl.vertex_entry, "vs_5_0")?;
    let fragment_blob = compile(&hlsl.source, &hlsl.fragment_entry, "ps_5_0")?;
    let mut vertex = None;
    let mut fragment = None;
    // SAFETY: The blobs hold bytecode that `D3DCompile` just produced for these stages.
    unsafe {
        device.CreateVertexShader(blob_bytes(&vertex_blob), None, Some(&mut vertex))?;
        device.CreatePixelShader(blob_bytes(&fragment_blob), None, Some(&mut fragment))?;
    }
    Ok(Pipeline {
        vertex: vertex.context("vertex shader missing")?,
        fragment: fragment.context("pixel shader missing")?,
        params_size,
    })
}

fn compile(source: &str, entry: &str, target: &str) -> Result<ID3DBlob> {
    let entry = CString::new(entry)?;
    let target = CString::new(target)?;
    let mut code = None;
    let mut errors = None;
    // SAFETY: `source` outlives the call, and the C strings are NUL-terminated.
    let result = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR::from_raw(entry.as_ptr().cast()),
            PCSTR::from_raw(target.as_ptr().cast()),
            D3DCOMPILE_IEEE_STRICTNESS | D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(error) = result {
        let message = errors
            .as_ref()
            .map(|blob| String::from_utf8_lossy(unsafe { blob_bytes(blob) }).into_owned())
            .unwrap_or_default();
        return Err(anyhow!("compiling HLSL {target:?}: {error} {message}"));
    }
    code.context("shader bytecode missing")
}

unsafe fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    unsafe { slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) }
}

#[cfg(test)]
mod tests {
    use crate::D3D11HeadlessRenderer;
    use gpui::{
        AppContext as _, Bounds, ContentMask, Context, Corners, DevicePixels, ExternalTexture,
        GpuContext, HeadlessAppContext, IntoElement, NoopTextSystem, PaintShader,
        PlatformHeadlessRenderer, PlatformTextures, Quad, Render, ScaledPixels, Scene,
        ShaderProgram, Styled as _, TextureFormat, Window, canvas, point, px, rgb, size,
    };
    use std::{rc::Rc, sync::Arc};
    use windows::Win32::Graphics::{
        Direct3D11::*,
        Dxgi::Common::{
            DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_D32_FLOAT,
            DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_SAMPLE_DESC,
        },
    };

    const COPY: &str = "fn shade(input: ShadeInput) -> vec4<f32> {\n\
        return textureLoad(t0, vec2<i32>(input.local), 0);\n\
    }";
    const TINT: &str = "struct ShaderParams { color: vec4<f32> }\n\
        fn shade(input: ShadeInput) -> vec4<f32> { return params.color; }";
    const LEVEL_ONE: &str = "fn shade(input: ShadeInput) -> vec4<f32> {\n\
        return textureLoad(t0, vec2<i32>(input.local), 1);\n\
    }";

    fn renderer() -> D3D11HeadlessRenderer {
        D3D11HeadlessRenderer::new().unwrap()
    }

    fn textures(renderer: &D3D11HeadlessRenderer) -> Rc<dyn PlatformTextures> {
        renderer
            .textures()
            .expect("shader quads need feature level 11_0")
    }

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        Bounds::new(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(width), ScaledPixels(height)),
        )
    }

    fn shader(
        program: &ShaderProgram,
        area: Bounds<ScaledPixels>,
        params: &[u8],
        textures: &[gpui::TextureId],
    ) -> PaintShader {
        let mut slots = [None; gpui::MAX_SHADER_TEXTURES];
        for (slot, texture) in slots.iter_mut().zip(textures) {
            *slot = Some(*texture);
        }
        PaintShader {
            order: 0,
            bounds: area,
            content_mask: ContentMask {
                bounds: area,
                ..Default::default()
            },
            opacity: 1.,
            program: program.clone(),
            params: params.into(),
            textures: slots,
        }
    }

    fn color_params(color: [f32; 4]) -> Vec<u8> {
        color.iter().flat_map(|value| value.to_ne_bytes()).collect()
    }

    fn render(
        renderer: &mut D3D11HeadlessRenderer,
        scene: &mut Scene,
        side: i32,
    ) -> image::RgbaImage {
        scene.finish();
        rgba(
            renderer
                .render_scene_to_image(scene, size(DevicePixels(side), DevicePixels(side)))
                .unwrap(),
        )
    }

    fn rgba(image: gpui::BgraImage) -> image::RgbaImage {
        let size = image.size();
        let rgba = image
            .pixels()
            .iter()
            .flat_map(|&[blue, green, red, alpha]| [red, green, blue, alpha])
            .collect();
        image::RgbaImage::from_raw(size.width.0 as u32, size.height.0 as u32, rgba).unwrap()
    }

    fn full_scene(program: &ShaderProgram, side: f32, textures: &[gpui::TextureId]) -> Scene {
        let mut scene = Scene::default();
        scene.insert_primitive(shader(
            program,
            bounds(0., 0., side, side),
            &color_params([0.; 4]),
            textures,
        ));
        scene
    }

    fn device(textures: &dyn PlatformTextures) -> ID3D11Device {
        match textures.gpu_context() {
            Some(GpuContext::Direct3D11 { device }) => device,
            other => panic!("expected a Direct3D 11 context, got {other:?}"),
        }
    }

    fn app_texture(
        device: &ID3D11Device,
        side: u32,
        format: DXGI_FORMAT,
        bind: D3D11_BIND_FLAG,
        samples: u32,
        mips: u32,
        initial: Option<&[u8]>,
    ) -> ID3D11Texture2D {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: side,
            Height: side,
            MipLevels: mips,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: samples,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let data = initial.map(|bytes| D3D11_SUBRESOURCE_DATA {
            pSysMem: bytes.as_ptr().cast(),
            SysMemPitch: side * 4,
            SysMemSlicePitch: 0,
        });
        let mut texture = None;
        unsafe {
            device
                .CreateTexture2D(
                    &desc,
                    data.as_ref().map(std::ptr::from_ref),
                    Some(&mut texture),
                )
                .unwrap();
        }
        texture.unwrap()
    }

    fn clear(device: &ID3D11Device, texture: &ID3D11Texture2D, color: [f32; 4]) {
        unsafe {
            let context = device.GetImmediateContext().unwrap();
            let mut view = None;
            device
                .CreateRenderTargetView(texture, None, Some(&mut view))
                .unwrap();
            context.ClearRenderTargetView(&view.unwrap(), &color);
        }
    }

    fn gradient() -> Vec<u8> {
        (0..256u32)
            .flat_map(|index| {
                let value = index as u8;
                [value, 255 - value, value.wrapping_mul(7), 255]
            })
            .collect()
    }

    #[test]
    fn created_texels_round_trip_exactly() {
        let mut renderer = renderer();
        let textures = textures(&renderer);
        let texture = textures
            .create(
                size(DevicePixels(16), DevicePixels(16)),
                TextureFormat::Bgra8Unorm,
            )
            .unwrap();
        textures
            .update(
                texture,
                Bounds::new(
                    point(DevicePixels(0), DevicePixels(0)),
                    size(DevicePixels(16), DevicePixels(16)),
                ),
                &gradient(),
                64,
            )
            .unwrap();
        let program = ShaderProgram::new(COPY);
        let image = render(
            &mut renderer,
            &mut full_scene(&program, 16., &[texture]),
            16,
        );
        for (index, pixel) in image.pixels().enumerate() {
            let value = index as u8;
            assert_eq!(
                pixel.0,
                [value.wrapping_mul(7), 255 - value, value, 255],
                "texel {index}"
            );
        }
    }

    #[test]
    fn partial_update_reads_strided_source() {
        let mut renderer = renderer();
        let textures = textures(&renderer);
        let texture = textures
            .create(
                size(DevicePixels(8), DevicePixels(8)),
                TextureFormat::Bgra8Unorm,
            )
            .unwrap();
        textures
            .update(
                texture,
                Bounds::new(
                    point(DevicePixels(0), DevicePixels(0)),
                    size(DevicePixels(8), DevicePixels(8)),
                ),
                &[0, 0, 0, 255].repeat(64),
                32,
            )
            .unwrap();
        let mut source = vec![0u8; 10 * 10 * 4];
        for y in 2..5 {
            for x in 3..5 {
                let index = (y * 10 + x) * 4;
                source[index..index + 4].copy_from_slice(&[0, 0, 255, 255]);
            }
        }
        textures
            .update(
                texture,
                Bounds::new(
                    point(DevicePixels(1), DevicePixels(4)),
                    size(DevicePixels(2), DevicePixels(3)),
                ),
                &source[(2 * 10 + 3) * 4..],
                40,
            )
            .unwrap();
        let program = ShaderProgram::new(COPY);
        let image = render(&mut renderer, &mut full_scene(&program, 8., &[texture]), 8);
        for (x, y, pixel) in image.enumerate_pixels() {
            let inside = (1..3).contains(&x) && (4..7).contains(&y);
            let expected = if inside {
                [255, 0, 0, 255]
            } else {
                [0, 0, 0, 255]
            };
            assert_eq!(pixel.0, expected, "pixel {x},{y}");
        }
    }

    #[test]
    fn follows_draw_order_mask_and_opacity() {
        let mut renderer = renderer();
        let program = ShaderProgram::new(TINT);
        let mut scene = Scene::default();
        scene.insert_primitive(Quad {
            bounds: bounds(0., 0., 32., 32.),
            content_mask: ContentMask {
                bounds: bounds(0., 0., 32., 32.),
                ..Default::default()
            },
            background: rgb(0x0000ff).into(),
            ..Default::default()
        });
        let mut rounded = shader(
            &program,
            bounds(0., 0., 32., 32.),
            &color_params([1., 0., 0., 1.]),
            &[],
        );
        rounded.content_mask.corner_radii = Corners::all(ScaledPixels(12.));
        scene.insert_primitive(rounded);
        scene.insert_primitive(Quad {
            bounds: bounds(24., 24., 8., 8.),
            content_mask: ContentMask {
                bounds: bounds(24., 24., 8., 8.),
                ..Default::default()
            },
            background: rgb(0x00ff00).into(),
            ..Default::default()
        });
        let mut faded = shader(
            &program,
            bounds(16., 0., 8., 8.),
            &color_params([1., 1., 1., 1.]),
            &[],
        );
        faded.opacity = 0.5;
        scene.insert_primitive(faded);
        let image = render(&mut renderer, &mut scene, 32);

        assert_eq!(image.get_pixel(0, 0).0, [0, 0, 255, 255]);
        assert_eq!(image.get_pixel(16, 16).0, [255, 0, 0, 255]);
        assert_eq!(image.get_pixel(28, 28).0, [0, 255, 0, 255]);
        let [red, green, blue, _] = image.get_pixel(20, 4).0;
        assert!(
            red == 255 && green.abs_diff(128) <= 1 && blue.abs_diff(128) <= 1,
            "{red} {green} {blue}"
        );
    }

    #[test]
    fn imported_texels_round_trip_exactly() {
        let mut renderer = renderer();
        let textures = textures(&renderer);
        let device = device(&*textures);
        let texture = app_texture(
            &device,
            16,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D11_BIND_SHADER_RESOURCE,
            1,
            1,
            Some(&gradient()),
        );
        let id = textures
            .import(ExternalTexture::Direct3D11(texture))
            .unwrap();
        let program = ShaderProgram::new(COPY);
        let image = render(&mut renderer, &mut full_scene(&program, 16., &[id]), 16);
        for (index, pixel) in image.pixels().enumerate() {
            let value = index as u8;
            assert_eq!(
                pixel.0,
                [value, 255 - value, value.wrapping_mul(7), 255],
                "texel {index}"
            );
        }
    }

    #[test]
    fn next_frame_sees_work_on_the_immediate_context() {
        let mut renderer = renderer();
        let textures = textures(&renderer);
        let device = device(&*textures);
        let texture = app_texture(
            &device,
            8,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D11_BIND_FLAG(D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0),
            1,
            1,
            None,
        );
        clear(&device, &texture, [0., 1., 0., 1.]);
        let id = textures
            .import(ExternalTexture::Direct3D11(texture))
            .unwrap();
        let program = ShaderProgram::new(COPY);
        let image = render(&mut renderer, &mut full_scene(&program, 8., &[id]), 8);
        assert!(image.pixels().all(|pixel| pixel.0 == [0, 255, 0, 255]));
    }

    #[test]
    fn imported_mipmapped_textures_show_the_level_a_shader_loads() {
        let mut renderer = renderer();
        let textures = textures(&renderer);
        let device = device(&*textures);
        let texture = app_texture(
            &device,
            8,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D11_BIND_FLAG(D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0),
            1,
            2,
            None,
        );
        unsafe {
            let context = device.GetImmediateContext().unwrap();
            for (mip, color) in [(0, [1., 0., 0., 1.]), (1, [0., 0., 1., 1.])] {
                let desc = D3D11_RENDER_TARGET_VIEW_DESC {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_RTV { MipSlice: mip },
                    },
                };
                let mut view = None;
                device
                    .CreateRenderTargetView(&texture, Some(&desc), Some(&mut view))
                    .unwrap();
                context.ClearRenderTargetView(&view.unwrap(), &color);
            }
        }
        let id = textures
            .import(ExternalTexture::Direct3D11(texture))
            .unwrap();
        let program = ShaderProgram::new(LEVEL_ONE);
        let image = render(&mut renderer, &mut full_scene(&program, 4., &[id]), 4);
        assert!(
            image.pixels().all(|pixel| pixel.0 == [0, 0, 255, 255]),
            "{:?}",
            image.get_pixel(0, 0)
        );
    }

    #[test]
    fn rejects_textures_the_shader_quad_cannot_read() {
        let renderer = renderer();
        let textures = textures(&renderer);
        let device = device(&*textures);
        let cases = [
            (
                DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
                D3D11_BIND_SHADER_RESOURCE,
                1,
                "sRGB",
            ),
            (DXGI_FORMAT_D32_FLOAT, D3D11_BIND_DEPTH_STENCIL, 1, "depth"),
            (
                DXGI_FORMAT_R8G8B8A8_UNORM,
                D3D11_BIND_RENDER_TARGET,
                1,
                "write-only",
            ),
            (
                DXGI_FORMAT_R8G8B8A8_UNORM,
                D3D11_BIND_FLAG(D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0),
                4,
                "multisampled",
            ),
        ];
        for (format, bind, samples, label) in cases {
            let texture = app_texture(&device, 4, format, bind, samples, 1, None);
            assert!(
                textures
                    .import(ExternalTexture::Direct3D11(texture))
                    .is_err(),
                "{label} texture was imported"
            );
        }
    }

    #[test]
    fn imported_textures_reject_updates() {
        let renderer = renderer();
        let textures = textures(&renderer);
        let device = device(&*textures);
        let texture = app_texture(
            &device,
            4,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            D3D11_BIND_SHADER_RESOURCE,
            1,
            1,
            None,
        );
        let id = textures
            .import(ExternalTexture::Direct3D11(texture))
            .unwrap();
        let rect = Bounds::new(
            point(DevicePixels(0), DevicePixels(0)),
            size(DevicePixels(4), DevicePixels(4)),
        );
        assert!(textures.update(id, rect, &[0; 64], 16).is_err());
    }

    #[test]
    fn removal_waits_for_the_next_frame() {
        let mut renderer = renderer();
        let textures = textures(&renderer);
        let texture = textures
            .create(
                size(DevicePixels(4), DevicePixels(4)),
                TextureFormat::Bgra8Unorm,
            )
            .unwrap();
        textures
            .update(
                texture,
                Bounds::new(
                    point(DevicePixels(0), DevicePixels(0)),
                    size(DevicePixels(4), DevicePixels(4)),
                ),
                &[255, 255, 255, 255].repeat(16),
                16,
            )
            .unwrap();
        let program = ShaderProgram::new(COPY);
        textures.remove(texture);

        let image = render(&mut renderer, &mut full_scene(&program, 4., &[texture]), 4);
        assert!(image.pixels().all(|pixel| pixel.0 == [255, 255, 255, 255]));
        let image = render(&mut renderer, &mut full_scene(&program, 4., &[texture]), 4);
        assert!(image.pixels().all(|pixel| pixel.0 == [0, 0, 0, 255]));
    }

    #[test]
    fn texture_ids_are_unique_across_renderers() {
        let first = renderer();
        let second = renderer();
        let side = size(DevicePixels(1), DevicePixels(1));
        let a = textures(&first)
            .create(side, TextureFormat::Bgra8Unorm)
            .unwrap();
        let b = textures(&second)
            .create(side, TextureFormat::Bgra8Unorm)
            .unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn mismatched_params_skip_the_quad() {
        let mut renderer = renderer();
        let program = ShaderProgram::new(TINT);
        let mut scene = Scene::default();
        scene.insert_primitive(shader(&program, bounds(0., 0., 4., 4.), &[0; 8], &[]));
        let image = render(&mut renderer, &mut scene, 4);
        assert!(image.pixels().all(|pixel| pixel.0 == [0, 0, 0, 255]));
    }

    struct ViewportView {
        program: ShaderProgram,
        texture: Option<gpui::TextureId>,
    }

    impl Render for ViewportView {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let texture = *self.texture.get_or_insert_with(|| {
                let Some(GpuContext::Direct3D11 { device }) = window.gpu_context() else {
                    panic!("the test window exposes no Direct3D 11 context");
                };
                let texture = app_texture(
                    &device,
                    64,
                    DXGI_FORMAT_R8G8B8A8_UNORM,
                    D3D11_BIND_FLAG(D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0),
                    1,
                    1,
                    None,
                );
                clear(&device, &texture, [0., 0., 1., 1.]);
                window
                    .import_texture(ExternalTexture::Direct3D11(texture))
                    .unwrap()
            });
            let program = self.program.clone();
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    window
                        .paint_shader(bounds, &program, &color_params([0.; 4]), &[texture])
                        .unwrap();
                },
            )
            .size_full()
        }
    }

    #[test]
    fn window_paints_a_texture_drawn_on_its_device_during_render() {
        let mut cx = HeadlessAppContext::with_platform(
            Arc::new(NoopTextSystem::new()),
            Arc::new(()),
            || {
                Ok(Some(
                    Box::new(D3D11HeadlessRenderer::new()?) as Box<dyn PlatformHeadlessRenderer>
                ))
            },
        );
        let window = cx
            .open_window(size(px(8.), px(8.)), |_, cx| {
                cx.new(|_| ViewportView {
                    program: ShaderProgram::new(COPY),
                    texture: None,
                })
            })
            .unwrap();
        cx.run_until_parked();
        let image = rgba(cx.capture_screenshot(window.into()).unwrap());
        assert!(image.width() > 0);
        assert!(
            image.pixels().all(|pixel| pixel.0 == [0, 0, 255, 255]),
            "{:?}",
            image.get_pixel(0, 0)
        );
    }
}
