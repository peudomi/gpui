#![cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]

use gpui::{
    AppContext as _, Context, HeadlessAppContext, IntoElement, Render, ShaderProgram, Styled as _,
    TextureId, Window, canvas, px, size,
};
use gpui_native_gpu::{
    AddressMode, BlendState, BufferDesc, BufferUsage, ColorAttachment, ColorTarget,
    CompareFunction, DepthAttachment, DepthState, Extent, FilterMode, GpuDevice, GpuError,
    IndexFormat, LoadOp, RenderPassDesc, RenderPipeline, RenderPipelineDesc, SamplerDesc, StoreOp,
    Texture, TextureData, TextureDesc, TextureFormat, TextureRegion, TextureUsage, Topology,
    VertexAttribute, VertexBufferLayout, VertexFormat,
};
use gpui_native_gpu_tests::{MESH, TEXTURED, device};
use std::sync::Arc;

const SIDE: u32 = 32;
const CLEAR: [f64; 4] = [0., 0., 0., 1.];

fn mesh_pipeline(device: &GpuDevice, sample_count: u32, depth: bool) -> RenderPipeline {
    let shader = device.create_shader(&MESH).unwrap();
    let attributes = [
        VertexAttribute {
            location: 0,
            format: VertexFormat::Float32x3,
            offset: 0,
        },
        VertexAttribute {
            location: 1,
            format: VertexFormat::Float32x4,
            offset: 12,
        },
    ];
    device
        .create_render_pipeline(&RenderPipelineDesc {
            label: Some("mesh"),
            shader: &shader,
            vertex_entry: "vs_main",
            fragment_entry: "fs_main",
            vertex_buffers: &[VertexBufferLayout {
                stride: 28,
                attributes: &attributes,
            }],
            topology: Topology::TriangleList,
            cull_mode: Default::default(),
            front_face: Default::default(),
            color_targets: &[ColorTarget {
                format: TextureFormat::Rgba8Unorm,
                blend: None,
            }],
            depth: depth.then_some(DepthState {
                format: TextureFormat::Depth32Float,
                write: true,
                compare: CompareFunction::Less,
            }),
            sample_count,
        })
        .unwrap()
}

fn vertices(triangles: &[([f32; 3], [f32; 4])]) -> Vec<u8> {
    let corners = [[-1., -1.], [3., -1.], [-1., 3.]];
    let mut bytes = Vec::new();
    for (offset, color) in triangles {
        for [x, y] in corners {
            for value in [x + offset[0], y + offset[1], offset[2]]
                .iter()
                .chain(color)
            {
                bytes.extend_from_slice(&value.to_ne_bytes());
            }
        }
    }
    bytes
}

fn target(device: &GpuDevice, format: TextureFormat, samples: u32, transient: bool) -> Texture {
    let usage = if samples > 1 || format.is_depth() {
        TextureUsage::RENDER_TARGET
    } else {
        TextureUsage::RENDER_TARGET | TextureUsage::SAMPLED
    };
    device
        .create_texture(&TextureDesc {
            sample_count: samples,
            transient,
            ..TextureDesc::new(Extent::new(SIDE, SIDE), format, usage)
        })
        .unwrap()
}

struct Viewport {
    resolve: Texture,
    color: Texture,
    depth: Texture,
    pipeline: RenderPipeline,
    vertices: gpui_native_gpu::Buffer,
}

impl Viewport {
    fn new(device: &GpuDevice, triangles: &[([f32; 3], [f32; 4])]) -> Self {
        let transient = device.capabilities().transient_attachments;
        let data = vertices(triangles);
        Self {
            resolve: target(device, TextureFormat::Rgba8Unorm, 1, false),
            color: target(device, TextureFormat::Rgba8Unorm, 4, transient),
            depth: target(device, TextureFormat::Depth32Float, 4, transient),
            pipeline: mesh_pipeline(device, 4, true),
            vertices: device
                .create_buffer(
                    &BufferDesc {
                        label: None,
                        size: data.len() as u64,
                        usage: BufferUsage::VERTEX,
                    },
                    Some(&data),
                )
                .unwrap(),
        }
    }

    fn render(&self, frame: &mut gpui_native_gpu::Frame<'_>) {
        let mut pass = frame
            .render_pass(&RenderPassDesc {
                color: &[ColorAttachment {
                    texture: &self.color,
                    resolve: Some(&self.resolve),
                    load: LoadOp::Clear(CLEAR),
                    store: StoreOp::Discard,
                }],
                depth: Some(DepthAttachment {
                    texture: &self.depth,
                    load: LoadOp::Clear(1.),
                    store: StoreOp::Discard,
                }),
            })
            .unwrap();
        pass.set_pipeline(&self.pipeline).unwrap();
        pass.set_vertex_buffer(0, &self.vertices, 0).unwrap();
        let count = (self.vertices.size() / 28) as u32;
        pass.draw(0..count).unwrap();
    }
}

fn pixel(data: &TextureData, x: u32, y: u32) -> [u8; 4] {
    let index = ((y * data.width + x) * 4) as usize;
    data.bytes[index..index + 4].try_into().unwrap()
}

fn screenshot_pixel(image: &gpui::BgraImage, x: u32, y: u32) -> [u8; 4] {
    let [blue, green, red, alpha] = image.pixels()[(y * image.size().width.0 as u32 + x) as usize];
    [red, green, blue, alpha]
}

#[test]
fn msaa_mesh_resolves_with_depth_testing() {
    let device = device();
    let far_red = ([0., 0., 0.75], [1., 0., 0., 1.]);
    let near_green_half = ([1., 0., 0.25], [0., 1., 0., 1.]);
    let viewport = Viewport::new(&device, &[near_green_half, far_red]);
    let mut frame = device.begin_frame_on_default_queue().unwrap();
    viewport.render(&mut frame);
    frame.submit().unwrap();

    let data = device
        .read_texture_blocking(&viewport.resolve, TextureRegion::whole(&viewport.resolve))
        .unwrap();
    assert_eq!(data.bytes.len(), (SIDE * SIDE * 4) as usize);
    assert_eq!(pixel(&data, 4, 16), [255, 0, 0, 255]);
    assert_eq!(pixel(&data, 28, 16), [0, 255, 0, 255]);
}

#[test]
fn sampled_texels_and_uniform_offsets_round_trip() {
    let device = device();
    let source = device
        .create_texture(&TextureDesc::new(
            Extent::new(SIDE, SIDE),
            TextureFormat::Rgba8Unorm,
            TextureUsage::SAMPLED,
        ))
        .unwrap();
    let texels: Vec<u8> = (0..SIDE * SIDE)
        .flat_map(|index| {
            let value = index as u8;
            [value, 255 - value, value.wrapping_mul(7), 255]
        })
        .collect();
    let uniforms = device
        .create_buffer(
            &BufferDesc {
                label: None,
                size: 512,
                usage: BufferUsage::UNIFORM,
            },
            None,
        )
        .unwrap();
    let sampler = device
        .create_sampler(&SamplerDesc {
            mag_filter: FilterMode::Nearest,
            min_filter: FilterMode::Nearest,
            mip_filter: None,
            address_mode: AddressMode::ClampToEdge,
        })
        .unwrap();
    let shader = device.create_shader(&TEXTURED).unwrap();
    let pipeline = device
        .create_render_pipeline(&RenderPipelineDesc {
            label: None,
            shader: &shader,
            vertex_entry: "vs_main",
            fragment_entry: "fs_main",
            vertex_buffers: &[],
            topology: Topology::TriangleStrip,
            cull_mode: Default::default(),
            front_face: Default::default(),
            color_targets: &[ColorTarget {
                format: TextureFormat::Rgba8Unorm,
                blend: Some(BlendState::ALPHA_BLENDING),
            }],
            depth: None,
            sample_count: 1,
        })
        .unwrap();
    let output = target(&device, TextureFormat::Rgba8Unorm, 1, false);

    let mut frame = device.begin_frame_on_default_queue().unwrap();
    frame
        .write_texture(
            &source,
            TextureRegion::whole(&source),
            &texels,
            SIDE as usize * 4,
        )
        .unwrap();
    let one: Vec<u8> = [1f32; 4]
        .iter()
        .flat_map(|value| value.to_ne_bytes())
        .collect();
    frame.write_buffer(&uniforms, 256, &one).unwrap();
    {
        let mut pass = frame
            .render_pass(&RenderPassDesc {
                color: &[ColorAttachment {
                    texture: &output,
                    resolve: None,
                    load: LoadOp::Clear(CLEAR),
                    store: StoreOp::Store,
                }],
                depth: None,
            })
            .unwrap();
        pass.set_pipeline(&pipeline).unwrap();
        pass.set_texture(0, &source).unwrap();
        pass.set_sampler(1, &sampler).unwrap();
        assert!(matches!(
            pass.set_buffer(2, &uniforms, 4),
            Err(GpuError::InvalidArgument(_))
        ));
        pass.set_buffer(2, &uniforms, 256).unwrap();
        pass.draw(0..4).unwrap();
    }
    frame.submit().unwrap();

    let data = device
        .read_texture_blocking(&output, TextureRegion::whole(&output))
        .unwrap();
    assert_eq!(data.bytes, texels);
    let corner = device
        .read_texture_blocking(
            &output,
            TextureRegion {
                x: 30,
                y: 31,
                width: 2,
                height: 1,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(corner.bytes, texels[(31 * SIDE as usize + 30) * 4..][..8]);
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[test]
fn resources_stay_on_the_queue_that_first_used_them() {
    use objc2_metal::{MTLCreateSystemDefaultDevice, MTLDevice as _};

    let device = device();
    let other_queue = {
        let raw = MTLCreateSystemDefaultDevice().unwrap();
        GpuDevice::from_raw(raw.clone(), raw.newCommandQueue().unwrap()).unwrap()
    };
    let viewport = Viewport::new(&device, &[([0., 0., 0.5], [1., 1., 1., 1.])]);
    let mut frame = device.begin_frame_on_default_queue().unwrap();
    viewport.render(&mut frame);
    frame.submit().unwrap();

    let mut frame = other_queue.begin_frame_on_default_queue().unwrap();
    let result = frame.render_pass(&RenderPassDesc {
        color: &[ColorAttachment {
            texture: &viewport.resolve,
            resolve: None,
            load: LoadOp::Load,
            store: StoreOp::Store,
        }],
        depth: None,
    });
    assert!(matches!(result, Err(GpuError::QueueMismatch)));
}

#[test]
fn rejects_sizes_metal_would_abort_on() {
    let device = device();
    for size in [Extent::new(0, 4), Extent::new(4, 16385)] {
        let result = device.create_texture(&TextureDesc::new(
            size,
            TextureFormat::Rgba8Unorm,
            TextureUsage::SAMPLED,
        ));
        assert!(
            matches!(result, Err(GpuError::InvalidArgument(_))),
            "{size:?}"
        );
    }
    let readable = device.create_texture(&TextureDesc {
        transient: true,
        ..TextureDesc::new(
            Extent::new(4, 4),
            TextureFormat::Rgba8Unorm,
            TextureUsage::RENDER_TARGET | TextureUsage::SAMPLED,
        )
    });
    assert!(readable.is_err());
}

const COPY: &str = "fn shade(input: ShadeInput) -> vec4<f32> {
    return textureLoad(t0, vec2<i32>(input.local), 0);
}";

struct ViewportView {
    device: Option<GpuDevice>,
    viewport: Option<Viewport>,
    texture: Option<TextureId>,
    readback: Option<TextureData>,
    program: ShaderProgram,
}

impl Render for ViewportView {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if self.texture.is_none() {
            let device = GpuDevice::for_window(window).unwrap();
            let viewport = Viewport::new(
                &device,
                &[
                    ([0., 0., 0.75], [1., 0.5, 0.25, 1.]),
                    ([1., 1., 0.25], [0.2, 0.4, 0.6, 1.]),
                ],
            );
            let mut frame = device.begin_frame(window).unwrap();
            viewport.render(&mut frame);
            frame.submit().unwrap();
            self.texture = Some(viewport.resolve.import(window).unwrap());
            self.readback = Some(
                device
                    .read_texture_blocking(
                        &viewport.resolve,
                        TextureRegion::whole(&viewport.resolve),
                    )
                    .unwrap(),
            );
            self.viewport = Some(viewport);
            drop(device);
        }
        let texture = self.texture.unwrap();
        let program = self.program.clone();
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                window
                    .paint_shader(bounds, &program, &[0; 16], &[texture])
                    .unwrap();
            },
        )
        .size_full()
    }
}

#[test]
fn imported_and_readback_paths_match_byte_for_byte() {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_platform::current_text_system(),
        Arc::new(()),
        gpui_platform::current_headless_renderer,
    );
    let window = cx
        .open_window(size(px(SIDE as f32), px(SIDE as f32)), |_, cx| {
            cx.new(|_| ViewportView {
                device: None,
                viewport: None,
                texture: None,
                readback: None,
                program: ShaderProgram::new(COPY),
            })
        })
        .unwrap();
    cx.run_until_parked();
    let image = cx.capture_screenshot(window.into()).unwrap();
    let readback = cx
        .update_window(window.into(), |root, _, cx| {
            root.downcast::<ViewportView>()
                .unwrap()
                .read(cx)
                .readback
                .clone()
                .unwrap()
        })
        .unwrap();
    for y in 0..SIDE.min(image.size().height.0 as u32) {
        for x in 0..SIDE.min(image.size().width.0 as u32) {
            assert_eq!(
                screenshot_pixel(&image, x, y),
                pixel(&readback, x, y),
                "pixel {x},{y}"
            );
        }
    }
}

#[cfg(feature = "runtime_shaders")]
#[test]
fn shaders_translate_at_runtime_without_binaries() {
    let device = device();
    let runtime =
        gpui_native_gpu::ShaderSource::runtime("mesh", include_str!("../shaders/mesh.wgsl"));
    assert!(device.create_shader(&runtime).is_ok());
}

const LOD: &str = "struct ShaderParams { lod: vec4<f32> }
fn shade(input: ShadeInput) -> vec4<f32> {
    return textureLoad(t0, vec2<i32>(input.local), i32(params.lod.x));
}";

struct MipView {
    texture: Option<(GpuDevice, Texture, TextureId)>,
    level: Option<TextureData>,
    program: ShaderProgram,
}

impl Render for MipView {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if self.texture.is_none() {
            let device = GpuDevice::for_window(window).unwrap();
            let texture = device
                .create_texture(&TextureDesc {
                    mip_levels: 3,
                    ..TextureDesc::new(
                        Extent::new(SIDE * 2, SIDE * 2),
                        TextureFormat::Rgba8Unorm,
                        TextureUsage::SAMPLED | TextureUsage::RENDER_TARGET,
                    )
                })
                .unwrap();
            let texels: Vec<u8> = (0..SIDE * SIDE * 4)
                .flat_map(|index| {
                    let (x, y) = (index % (SIDE * 2), index / (SIDE * 2));
                    [
                        (x * 4) as u8,
                        (y * 4) as u8,
                        ((x / 2 + y / 2) % 2 * 255) as u8,
                        255,
                    ]
                })
                .collect();
            let mut frame = device.begin_frame(window).unwrap();
            frame
                .write_texture(
                    &texture,
                    TextureRegion::whole(&texture),
                    &texels,
                    SIDE as usize * 8,
                )
                .unwrap();
            frame.generate_mips(&texture).unwrap();
            frame.submit().unwrap();
            let id = texture.import(window).unwrap();
            self.level = Some(
                device
                    .read_texture_blocking(
                        &texture,
                        TextureRegion {
                            mip: 1,
                            width: SIDE,
                            height: SIDE,
                            ..Default::default()
                        },
                    )
                    .unwrap(),
            );
            self.texture = Some((device, texture, id));
        }
        let id = self.texture.as_ref().unwrap().2;
        let program = self.program.clone();
        let params: Vec<u8> = [1f32, 0., 0., 0.]
            .iter()
            .flat_map(|value| value.to_ne_bytes())
            .collect();
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                window
                    .paint_shader(bounds, &program, &params, &[id])
                    .unwrap();
            },
        )
        .size_full()
    }
}

#[test]
fn imported_mipmapped_textures_show_the_level_a_shader_loads() {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_platform::current_text_system(),
        Arc::new(()),
        gpui_platform::current_headless_renderer,
    );
    let window = cx
        .open_window(size(px(SIDE as f32), px(SIDE as f32)), |_, cx| {
            cx.new(|_| MipView {
                texture: None,
                level: None,
                program: ShaderProgram::new(LOD),
            })
        })
        .unwrap();
    cx.run_until_parked();
    let image = cx.capture_screenshot(window.into()).unwrap();
    let level = cx
        .update_window(window.into(), |root, _, cx| {
            root.downcast::<MipView>()
                .unwrap()
                .read(cx)
                .level
                .clone()
                .unwrap()
        })
        .unwrap();
    assert_ne!(level.bytes[..4], level.bytes[4..8]);
    for y in 0..SIDE.min(image.size().height.0 as u32) {
        for x in 0..SIDE.min(image.size().width.0 as u32) {
            assert_eq!(
                screenshot_pixel(&image, x, y),
                pixel(&level, x, y),
                "pixel {x},{y}"
            );
        }
    }
}

#[test]
fn indexed_draws_read_indices_from_an_offset_with_a_base_vertex() {
    let device = device();
    let pipeline = mesh_pipeline(&device, 1, false);
    let mut bytes = Vec::new();
    for ([left, right], color) in [
        ([-1f32, 0.], [1f32, 0., 0., 1.]),
        ([0., 1.], [0., 1., 0., 1.]),
    ] {
        for (x, y) in [(left, -1f32), (right, -1.), (left, 1.), (right, 1.)] {
            for value in [x, y, 0.5].iter().chain(&color) {
                bytes.extend_from_slice(&value.to_ne_bytes());
            }
        }
    }
    let vertices = device
        .create_buffer(
            &BufferDesc {
                label: None,
                size: bytes.len() as u64,
                usage: BufferUsage::VERTEX,
            },
            Some(&bytes),
        )
        .unwrap();
    let indices: Vec<u8> = [9u16, 9, 0, 1, 2, 2, 1, 3]
        .iter()
        .flat_map(|index| index.to_ne_bytes())
        .collect();
    let index_buffer = device
        .create_buffer(
            &BufferDesc {
                label: None,
                size: indices.len() as u64,
                usage: BufferUsage::INDEX,
            },
            Some(&indices),
        )
        .unwrap();
    let color = target(&device, TextureFormat::Rgba8Unorm, 1, false);
    let mut frame = device.begin_frame_on_default_queue().unwrap();
    {
        let mut pass = frame
            .render_pass(&RenderPassDesc {
                color: &[ColorAttachment {
                    texture: &color,
                    resolve: None,
                    load: LoadOp::Clear(CLEAR),
                    store: StoreOp::Store,
                }],
                depth: None,
            })
            .unwrap();
        pass.set_pipeline(&pipeline).unwrap();
        pass.set_vertex_buffer(0, &vertices, 0).unwrap();
        assert!(matches!(
            pass.draw_indexed(0..6, 0),
            Err(GpuError::InvalidArgument(_))
        ));
        assert!(matches!(
            pass.set_index_buffer(&vertices, 4, IndexFormat::Uint16),
            Err(GpuError::InvalidArgument(_))
        ));
        assert!(matches!(
            pass.set_index_buffer(&index_buffer, 2, IndexFormat::Uint16),
            Err(GpuError::InvalidArgument(_))
        ));
        pass.set_index_buffer(&index_buffer, 4, IndexFormat::Uint16)
            .unwrap();
        assert!(matches!(
            pass.draw_indexed(0..7, 0),
            Err(GpuError::InvalidArgument(_))
        ));
        pass.draw_indexed(0..6, 0).unwrap();
        pass.draw_indexed(0..6, 4).unwrap();
    }
    frame.submit().unwrap();
    let data = device
        .read_texture_blocking(&color, TextureRegion::whole(&color))
        .unwrap();
    assert_eq!(pixel(&data, 4, SIDE / 2), [255, 0, 0, 255]);
    assert_eq!(pixel(&data, SIDE - 4, SIDE / 2), [0, 255, 0, 255]);
}

#[test]
fn texture_writes_accept_any_row_stride() {
    let device = device();
    let texture = target(&device, TextureFormat::Rgba8Unorm, 1, false);
    let region = TextureRegion {
        x: 2,
        y: 1,
        width: 5,
        height: 3,
        ..Default::default()
    };
    for stride in [20, 28, 22, 200] {
        let data: Vec<u8> = (0..stride * 3)
            .map(|index| (index * 7 + stride) as u8)
            .collect();
        let mut frame = device.begin_frame_on_default_queue().unwrap();
        frame
            .write_texture(&texture, region, &data[..stride * 2 + 20], stride)
            .unwrap();
        frame.submit().unwrap();
        let read = device.read_texture_blocking(&texture, region).unwrap();
        let expected: Vec<u8> = data
            .chunks(stride)
            .flat_map(|line| line[..20].to_vec())
            .collect();
        assert_eq!(read.bytes, expected, "stride {stride}");
    }
}

struct QueueView {
    captured: Option<(GpuDevice, gpui_native_gpu::Queue)>,
}

impl Render for QueueView {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if self.captured.is_none() {
            let device = GpuDevice::for_window(window).unwrap();
            let queue = device.window_queue(window).unwrap();
            self.captured = Some((device, queue));
        }
        canvas(|_, _, _| {}, |_, _, _, _| {}).size_full()
    }
}

#[test]
fn frames_start_on_a_window_queue_without_the_window() {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_platform::current_text_system(),
        Arc::new(()),
        gpui_platform::current_headless_renderer,
    );
    let window = cx
        .open_window(size(px(SIDE as f32), px(SIDE as f32)), |_, cx| {
            cx.new(|_| QueueView { captured: None })
        })
        .unwrap();
    cx.run_until_parked();
    let (device, queue) = cx
        .update_window(window.into(), |root, _, cx| {
            root.downcast::<QueueView>()
                .unwrap()
                .update(cx, |view, _| view.captured.take().unwrap())
        })
        .unwrap();
    let texture = target(&device, TextureFormat::Rgba8Unorm, 1, false);
    let texels = vec![7u8; (SIDE * SIDE * 4) as usize];
    let mut frame = device.begin_frame_on(&queue).unwrap();
    frame
        .write_texture(
            &texture,
            TextureRegion::whole(&texture),
            &texels,
            SIDE as usize * 4,
        )
        .unwrap();
    frame.submit().unwrap();
    let read = device
        .read_texture_blocking(&texture, TextureRegion::whole(&texture))
        .unwrap();
    assert_eq!(read.bytes, texels);
}
