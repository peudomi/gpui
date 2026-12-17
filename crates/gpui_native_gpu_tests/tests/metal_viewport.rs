#![cfg(any(target_os = "macos", target_os = "ios"))]

use gpui::{
    AppContext as _, Context, HeadlessAppContext, IntoElement, Render, ShaderProgram, Styled as _,
    TextureId, Window, canvas, px, size,
};
use gpui_native_gpu::{
    Buffer, BufferDesc, BufferUsage, ColorTarget, CompareFunction, DepthState, Extent, GpuDevice,
    GpuError, RenderPipeline, RenderPipelineDesc, TextureData, TextureRegion, Topology,
    VertexAttribute, VertexBufferLayout, VertexFormat, ViewportAttachments, ViewportTarget,
    ViewportTargetDesc,
};
use gpui_native_gpu_tests::MESH;
use objc2_metal::{MTLCreateSystemDefaultDevice, MTLDevice as _};
use std::sync::Arc;

const SIDE: u32 = 32;

fn device() -> GpuDevice {
    let device = MTLCreateSystemDefaultDevice().expect("a Metal device");
    let queue = device.newCommandQueue().expect("a command queue");
    GpuDevice::from_raw(device, queue).unwrap()
}

struct Scene {
    pipeline: RenderPipeline,
    vertices: Buffer,
    count: u32,
}

impl Scene {
    fn new(device: &GpuDevice, desc: &ViewportTargetDesc<'_>) -> Self {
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
        let pipeline = device
            .create_render_pipeline(&RenderPipelineDesc {
                label: None,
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
                    format: desc.color_format,
                    blend: None,
                }],
                depth: desc.depth_format.map(|format| DepthState {
                    format,
                    write: true,
                    compare: CompareFunction::Less,
                }),
                sample_count: desc.sample_count,
            })
            .unwrap();
        let triangles: [([f32; 3], [f32; 4]); 2] = [
            ([1., 0., 0.25], [0., 1., 0., 1.]),
            ([0., 0., 0.75], [1., 0., 0., 1.]),
        ];
        let mut bytes = Vec::new();
        for (offset, color) in triangles {
            for [x, y] in [[-1., -1.], [3., -1.], [-1., 3.]] {
                for value in [x + offset[0], y + offset[1], offset[2]]
                    .iter()
                    .chain(&color)
                {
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
        Self {
            pipeline,
            vertices,
            count: 6,
        }
    }

    fn render(&self, device: &GpuDevice, target: &ViewportTarget, window: Option<&Window>) {
        let mut frame = match window {
            Some(window) => device.begin_frame(window).unwrap(),
            None => device.begin_frame_on_default_queue().unwrap(),
        };
        target
            .render(&mut frame, [0., 0., 0., 1.], |pass| {
                pass.set_pipeline(&self.pipeline)?;
                pass.set_vertex_buffer(0, &self.vertices, 0)?;
                pass.draw(0..self.count)
            })
            .unwrap();
        frame.submit().unwrap();
    }
}

fn read_image(device: &GpuDevice, target: &ViewportTarget) -> TextureData {
    let size = target.size();
    device
        .read_texture_blocking(
            target.texture(),
            TextureRegion {
                width: size.width,
                height: size.height,
                ..Default::default()
            },
        )
        .unwrap()
}

fn pixel(data: &TextureData, x: u32, y: u32) -> [u8; 4] {
    let index = ((y * data.width + x) * 4) as usize;
    data.bytes[index..index + 4].try_into().unwrap()
}

#[test]
fn allocation_grows_in_steps_and_shrinks_with_slack() {
    let device = device();
    let desc = ViewportTargetDesc::default();
    let mut target = ViewportTarget::new(&device, &desc, Extent::new(100, 50)).unwrap();
    assert_eq!(target.allocated_size(), Extent::new(256, 256));
    assert_eq!(target.uv_scale(), [100. / 256., 50. / 256.]);
    assert!(!target.resize(Extent::new(256, 200)).unwrap());
    assert!(target.resize(Extent::new(300, 200)).unwrap());
    assert_eq!(target.allocated_size(), Extent::new(512, 256));
    assert!(!target.resize(Extent::new(250, 200)).unwrap());
    assert!(target.resize(Extent::new(700, 200)).unwrap());
    assert!(target.resize(Extent::new(100, 200)).unwrap());
    assert_eq!(target.allocated_size(), Extent::new(256, 256));
    assert_eq!(target.size(), Extent::new(100, 200));
    assert!(matches!(
        target.resize(Extent::new(0, 10)),
        Err(GpuError::InvalidArgument(_))
    ));
}

#[test]
fn renders_into_the_image_area_in_every_attachment_mode() {
    let device = device();
    let mut images = Vec::new();
    for (sample_count, attachments, shared) in [
        (1, ViewportAttachments::Shared, false),
        (4, ViewportAttachments::PerViewport, false),
        (4, ViewportAttachments::Shared, true),
    ] {
        let desc = ViewportTargetDesc {
            sample_count,
            attachments,
            ..Default::default()
        };
        let scene = Scene::new(&device, &desc);
        let target = ViewportTarget::new(&device, &desc, Extent::new(40, 24)).unwrap();
        assert_eq!(target.shares_attachments(), shared);
        scene.render(&device, &target, None);
        let image = read_image(&device, &target);
        assert_eq!((image.width, image.height), (40, 24));
        assert_eq!(pixel(&image, 4, 12), [255, 0, 0, 255], "{attachments:?}");
        assert_eq!(pixel(&image, 36, 12), [0, 255, 0, 255], "{attachments:?}");
        images.push(image);
    }
    assert_eq!(images[1], images[2]);
}

#[test]
fn shared_attachments_grow_to_the_largest_target() {
    let device = device();
    let shared = ViewportTargetDesc {
        attachments: ViewportAttachments::Shared,
        ..Default::default()
    };
    let own = ViewportTargetDesc {
        attachments: ViewportAttachments::PerViewport,
        ..Default::default()
    };
    let scene = Scene::new(&device, &shared);
    let sizes = [
        Extent::new(40, 24),
        Extent::new(300, 520),
        Extent::new(64, 64),
    ];
    let targets: Vec<_> = sizes
        .iter()
        .map(|size| ViewportTarget::new(&device, &shared, *size).unwrap())
        .collect();
    for round in 0..2 {
        for (target, size) in targets.iter().zip(sizes) {
            scene.render(&device, target, None);
            let reference = ViewportTarget::new(&device, &own, size).unwrap();
            scene.render(&device, &reference, None);
            assert_eq!(
                read_image(&device, target),
                read_image(&device, &reference),
                "round {round}, {size:?}"
            );
        }
    }
}

const COPY: &str = "fn shade(input: ShadeInput) -> vec4<f32> {
    return textureLoad(t0, vec2<i32>(input.local), 0);
}";

struct ViewportView {
    device: Option<GpuDevice>,
    scene: Option<Scene>,
    target: Option<ViewportTarget>,
    size: Extent,
    attachments: ViewportAttachments,
    ids: Vec<TextureId>,
    readback: Option<TextureData>,
    program: ShaderProgram,
}

impl Render for ViewportView {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let device = self
            .device
            .get_or_insert_with(|| GpuDevice::for_window(window).unwrap());
        let desc = ViewportTargetDesc {
            attachments: self.attachments,
            ..Default::default()
        };
        let scene = self.scene.get_or_insert_with(|| Scene::new(device, &desc));
        let target = match &mut self.target {
            Some(target) => {
                target.resize(self.size).unwrap();
                target
            }
            None => self
                .target
                .insert(ViewportTarget::new(device, &desc, self.size).unwrap()),
        };
        scene.render(device, target, Some(window));
        let id = target.texture_id(window).unwrap();
        if self.ids.last() != Some(&id) {
            self.ids.push(id);
        }
        self.readback = Some(read_image(device, target));
        let program = self.program.clone();
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                window
                    .paint_shader(bounds, &program, &[0; 16], &[id])
                    .unwrap();
            },
        )
        .size_full()
    }
}

fn window_shows_the_target_and_reimports_after_recreation(attachments: ViewportAttachments) {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_platform::current_text_system(),
        Arc::new(()),
        gpui_platform::current_headless_renderer,
    );
    let window = cx
        .open_window(size(px(SIDE as f32), px(SIDE as f32)), |_, cx| {
            cx.new(|_| ViewportView {
                device: None,
                scene: None,
                target: None,
                size: Extent::new(SIDE, SIDE),
                attachments,
                ids: Vec::new(),
                readback: None,
                program: ShaderProgram::new(COPY),
            })
        })
        .unwrap();

    for (step, side) in [SIDE, 600].into_iter().enumerate() {
        cx.update_window(window.into(), |root, _, cx| {
            root.downcast::<ViewportView>()
                .unwrap()
                .update(cx, |view, cx| {
                    view.size = Extent::new(side, side);
                    cx.notify();
                })
        })
        .unwrap();
        cx.run_until_parked();
        let image = cx.capture_screenshot(window.into()).unwrap();
        let (readback, ids) = cx
            .update_window(window.into(), |root, _, cx| {
                let view = root.downcast::<ViewportView>().unwrap().read(cx);
                (view.readback.clone().unwrap(), view.ids.clone())
            })
            .unwrap();
        assert_eq!(ids.len(), step + 1);
        for y in 0..SIDE.min(image.height()) {
            for x in 0..SIDE.min(image.width()) {
                assert_eq!(
                    image.get_pixel(x, y).0,
                    pixel(&readback, x, y),
                    "{attachments:?} {side}: {x},{y}"
                );
            }
        }
    }
}

#[test]
fn window_shows_a_target_with_its_own_attachments() {
    window_shows_the_target_and_reimports_after_recreation(ViewportAttachments::PerViewport);
}

#[test]
fn window_shows_a_target_with_shared_attachments() {
    window_shows_the_target_and_reimports_after_recreation(ViewportAttachments::Shared);
}
