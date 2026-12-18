#![cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]

use futures::{FutureExt as _, executor::block_on};
use gpui_native_gpu::{
    BufferDesc, BufferUsage, ColorAttachment, ColorTarget, ComputePipelineDesc, Extent, GpuDevice,
    GpuError, LoadOp, RenderPassDesc, RenderPipelineDesc, StoreOp, Texture, TextureDesc,
    TextureFormat, TextureRegion, TextureUsage, Topology,
};
use gpui_native_gpu_tests::{COMPUTE, TARGETS, WORKGROUP, device};

const SIDE: u32 = 32;

fn texture(device: &GpuDevice, format: TextureFormat, usage: TextureUsage) -> Texture {
    device
        .create_texture(&TextureDesc::new(Extent::new(SIDE, SIDE), format, usage))
        .unwrap()
}

fn buffer(
    device: &GpuDevice,
    size: u64,
    usage: BufferUsage,
    contents: Option<&[u8]>,
) -> gpui_native_gpu::Buffer {
    device
        .create_buffer(
            &BufferDesc {
                label: None,
                size,
                usage,
            },
            contents,
        )
        .unwrap()
}

fn half(value: f32) -> [u8; 2] {
    if value == 0. {
        return [0, 0];
    }
    let bits = value.to_bits();
    let exponent = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let half = ((bits >> 16) & 0x8000) | ((exponent as u32) << 10) | ((bits >> 13) & 0x3ff);
    (half as u16).to_ne_bytes()
}

#[test]
fn compute_fills_storage_textures_and_counts_in_storage_buffers() {
    let device = device();
    assert!(device.capabilities().compute);
    let shader = device.create_shader(&COMPUTE).unwrap();
    let pipeline = |entry| {
        device
            .create_compute_pipeline(&ComputePipelineDesc {
                label: Some(entry),
                shader: &shader,
                entry,
            })
            .unwrap()
    };
    let (fill, report) = (pipeline("fill"), pipeline("report"));
    let pattern = texture(
        &device,
        TextureFormat::Rgba8Unorm,
        TextureUsage::STORAGE | TextureUsage::SAMPLED,
    );
    let count = texture(&device, TextureFormat::R32Float, TextureUsage::STORAGE);
    let blue = buffer(
        &device,
        16,
        BufferUsage::UNIFORM,
        Some(&[1f32, 0., 0., 0.].map(f32::to_ne_bytes).concat()),
    );
    let counts = buffer(&device, 16, BufferUsage::STORAGE, None);

    let mut frame = device.begin_frame_on_default_queue().unwrap();
    {
        let mut pass = frame.compute_pass().unwrap();
        assert!(matches!(
            pass.dispatch([1, 1, 1]),
            Err(GpuError::InvalidArgument(_))
        ));
        pass.set_pipeline(&fill).unwrap();
        pass.set_buffer(0, &blue, 0).unwrap();
        pass.set_texture(1, &pattern).unwrap();
        assert!(matches!(
            pass.set_texture(3, &pattern),
            Err(GpuError::InvalidArgument(_))
        ));
        pass.set_buffer(2, &counts, 0).unwrap();
        pass.dispatch([SIDE / 8, SIDE / 8, 1]).unwrap();
        assert!(matches!(
            pass.dispatch([65536, 1, 1]),
            Err(GpuError::InvalidArgument(_))
        ));
        pass.set_pipeline(&report).unwrap();
        pass.set_buffer(2, &counts, 0).unwrap();
        pass.set_texture(3, &count).unwrap();
        pass.dispatch([1, 1, 1]).unwrap();
    }
    let pattern_read = frame.read_texture(&pattern, TextureRegion::whole(&pattern));
    let count_read = frame.read_texture(
        &count,
        TextureRegion {
            width: 1,
            height: 1,
            ..Default::default()
        },
    );
    frame.submit().unwrap();

    let pattern = block_on(pattern_read).unwrap();
    for (y, x) in [(0, 0), (5, 17), (31, 31)] {
        let index = ((y * SIDE + x) * 4) as usize;
        assert_eq!(
            pattern.bytes[index..index + 4],
            [x as u8, y as u8, 255, 255]
        );
    }
    let count = block_on(count_read).unwrap();
    assert_eq!(count.bytes, ((SIDE * SIDE) as f32).to_ne_bytes());
}

#[test]
fn read_write_storage_textures_update_in_place() {
    let device = device();
    if !device.capabilities().read_write_storage_textures {
        return;
    }
    let shader = device.create_shader(&COMPUTE).unwrap();
    let double = device
        .create_compute_pipeline(&ComputePipelineDesc {
            label: None,
            shader: &shader,
            entry: "double",
        })
        .unwrap();
    let canvas = texture(&device, TextureFormat::Rgba16Float, TextureUsage::STORAGE);
    let texels: Vec<u8> = (0..SIDE * SIDE)
        .flat_map(|index| [half((index % 7) as f32), half(0.5), half(1.0), half(0.25)].concat())
        .collect();

    let mut frame = device.begin_frame_on_default_queue().unwrap();
    frame
        .write_texture(
            &canvas,
            TextureRegion::whole(&canvas),
            &texels,
            SIDE as usize * 8,
        )
        .unwrap();
    for _ in 0..2 {
        let mut pass = frame.compute_pass().unwrap();
        pass.set_pipeline(&double).unwrap();
        pass.set_texture(4, &canvas).unwrap();
        pass.dispatch([SIDE / 8, SIDE / 8, 1]).unwrap();
    }
    frame.submit().unwrap();

    let expected: Vec<u8> = (0..SIDE * SIDE)
        .flat_map(|index| [half(((index % 7) * 4) as f32), half(2.), half(4.), half(1.)].concat())
        .collect();
    let data = block_on(device.read_texture(&canvas, TextureRegion::whole(&canvas))).unwrap();
    assert_eq!(data.bytes, expected);
}

#[test]
fn fragment_shaders_write_several_targets() {
    let device = device();
    let shader = device.create_shader(&TARGETS).unwrap();
    let targets = [
        ColorTarget {
            format: TextureFormat::Rgba8Unorm,
            blend: None,
        },
        ColorTarget {
            format: TextureFormat::R32Float,
            blend: None,
        },
    ];
    let desc = RenderPipelineDesc {
        label: None,
        shader: &shader,
        vertex_entry: "vs_main",
        fragment_entry: "fs_main",
        vertex_buffers: &[],
        topology: Topology::TriangleList,
        cull_mode: Default::default(),
        front_face: Default::default(),
        color_targets: &targets,
        depth: None,
        sample_count: 1,
    };
    let pipeline = device.create_render_pipeline(&desc).unwrap();
    let color_only = device
        .create_render_pipeline(&RenderPipelineDesc {
            color_targets: &targets[..1],
            ..desc
        })
        .unwrap();
    let usage = TextureUsage::RENDER_TARGET | TextureUsage::SAMPLED;
    let color = texture(&device, TextureFormat::Rgba8Unorm, usage);
    let column = texture(&device, TextureFormat::R32Float, usage);
    let attachment = |texture| ColorAttachment {
        texture,
        resolve: None,
        load: LoadOp::Clear([0.; 4]),
        store: StoreOp::Store,
    };

    let mut frame = device.begin_frame_on_default_queue().unwrap();
    {
        let mut pass = frame
            .render_pass(&RenderPassDesc {
                color: &[attachment(&color), attachment(&column)],
                depth: None,
            })
            .unwrap();
        assert!(matches!(
            pass.set_pipeline(&color_only),
            Err(GpuError::InvalidArgument(_))
        ));
        pass.set_pipeline(&pipeline).unwrap();
        pass.draw(0..3).unwrap();
    }
    let color_read = frame.read_texture(&color, TextureRegion::whole(&color));
    let column_read = frame.read_texture(&column, TextureRegion::whole(&column));
    frame.submit().unwrap();

    let color = block_on(color_read).unwrap();
    for texel in color.bytes.chunks(4) {
        let expected = [64u8, 128, 191, 255];
        assert!(
            texel.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1),
            "{texel:?}"
        );
    }
    let column = block_on(column_read).unwrap();
    for (index, texel) in column.bytes.chunks(4).enumerate() {
        let x = (index as u32 % SIDE) as f32 + 0.5;
        assert_eq!(texel, x.to_ne_bytes(), "texel {index}");
    }
}

#[test]
fn vertex_indices_start_at_the_first_vertex_drawn() {
    let device = device();
    let shader = device.create_shader(&TARGETS).unwrap();
    let pipeline = device
        .create_render_pipeline(&RenderPipelineDesc {
            label: None,
            shader: &shader,
            vertex_entry: "vs_main",
            fragment_entry: "fs_main",
            vertex_buffers: &[],
            topology: Topology::TriangleList,
            cull_mode: Default::default(),
            front_face: Default::default(),
            color_targets: &[
                ColorTarget {
                    format: TextureFormat::Rgba8Unorm,
                    blend: None,
                },
                ColorTarget {
                    format: TextureFormat::R32Float,
                    blend: None,
                },
            ],
            depth: None,
            sample_count: 1,
        })
        .unwrap();
    let usage = TextureUsage::RENDER_TARGET | TextureUsage::SAMPLED;
    let color = texture(&device, TextureFormat::Rgba8Unorm, usage);
    let column = texture(&device, TextureFormat::R32Float, usage);
    let attachment = |texture| ColorAttachment {
        texture,
        resolve: None,
        load: LoadOp::Clear([0.; 4]),
        store: StoreOp::Store,
    };
    let mut frame = device.begin_frame_on_default_queue().unwrap();
    {
        let mut pass = frame
            .render_pass(&RenderPassDesc {
                color: &[attachment(&color), attachment(&column)],
                depth: None,
            })
            .unwrap();
        pass.set_pipeline(&pipeline).unwrap();
        pass.draw(3..6).unwrap();
    }
    frame.submit().unwrap();

    let data = device
        .read_texture_blocking(&color, TextureRegion::whole(&color))
        .unwrap();
    for (index, texel) in data.bytes.chunks(4).enumerate() {
        let (x, y) = (index as u32 % SIDE, index as u32 / SIDE);
        if x + y + 1 != SIDE {
            assert_eq!(texel[3] == 255, x + y + 1 > SIDE, "texel {x},{y}");
        }
    }
}

#[test]
fn reads_follow_submission() {
    let device = device();
    let target = texture(
        &device,
        TextureFormat::Rgba8Unorm,
        TextureUsage::SAMPLED | TextureUsage::RENDER_TARGET,
    );
    let first = vec![7u8; (SIDE * SIDE * 4) as usize];
    let second = vec![9u8; first.len()];

    let mut frame = device.begin_frame_on_default_queue().unwrap();
    frame
        .write_texture(
            &target,
            TextureRegion::whole(&target),
            &first,
            SIDE as usize * 4,
        )
        .unwrap();
    let mut in_frame = frame.read_texture(&target, TextureRegion::whole(&target));
    frame
        .write_texture(
            &target,
            TextureRegion::whole(&target),
            &second,
            SIDE as usize * 4,
        )
        .unwrap();
    assert!((&mut in_frame).now_or_never().is_none());
    frame.submit().unwrap();
    assert_eq!(block_on(in_frame).unwrap().bytes, first);

    let after = device.read_texture(&target, TextureRegion::whole(&target));
    assert_eq!(block_on(after).unwrap().bytes, second);

    let mut frame = device.begin_frame_on_default_queue().unwrap();
    let dropped = frame.read_texture(&target, TextureRegion::whole(&target));
    drop(frame);
    assert!(matches!(block_on(dropped), Err(GpuError::Dropped)));

    let outside = device.read_texture(
        &target,
        TextureRegion {
            x: SIDE,
            width: 1,
            height: 1,
            ..Default::default()
        },
    );
    assert!(matches!(
        outside.now_or_never(),
        Some(Err(GpuError::InvalidArgument(_)))
    ));
}

#[test]
fn array_storage_textures_update_each_layer() {
    let device = device();
    let shader = device.create_shader(&COMPUTE).unwrap();
    let add_layer = device
        .create_compute_pipeline(&ComputePipelineDesc {
            label: None,
            shader: &shader,
            entry: "add_layer",
        })
        .unwrap();
    let layers = device
        .create_texture(&TextureDesc {
            array_layers: 3,
            ..TextureDesc::new(
                Extent::new(SIDE, SIDE),
                TextureFormat::R32Float,
                TextureUsage::STORAGE,
            )
        })
        .unwrap();
    let single = texture(&device, TextureFormat::R32Float, TextureUsage::STORAGE);
    let base: Vec<u8> = (0..SIDE * SIDE)
        .flat_map(|index| (index as f32).to_ne_bytes())
        .collect();

    let mut frame = device.begin_frame_on_default_queue().unwrap();
    for layer in 0..3 {
        frame
            .write_texture(
                &layers,
                TextureRegion {
                    layer,
                    ..TextureRegion::whole(&layers)
                },
                &base,
                SIDE as usize * 4,
            )
            .unwrap();
    }
    {
        let mut pass = frame.compute_pass().unwrap();
        pass.set_pipeline(&add_layer).unwrap();
        assert!(matches!(
            pass.set_texture(3, &layers),
            Err(GpuError::InvalidArgument(_))
        ));
        pass.set_texture(5, &layers).unwrap();
        pass.dispatch([SIDE / 8, SIDE / 8, 3]).unwrap();
        pass.set_texture(5, &single).unwrap();
        pass.dispatch([SIDE / 8, SIDE / 8, 1]).unwrap();
    }
    let single_read = frame.read_texture(&single, TextureRegion::whole(&single));
    let reads: Vec<_> = (0..3)
        .map(|layer| {
            frame.read_texture(
                &layers,
                TextureRegion {
                    layer,
                    ..TextureRegion::whole(&layers)
                },
            )
        })
        .collect();
    frame.submit().unwrap();

    for (layer, read) in reads.into_iter().enumerate() {
        let expected: Vec<u8> = (0..SIDE * SIDE)
            .flat_map(|index| (index as f32 + layer as f32 + 1.).to_ne_bytes())
            .collect();
        assert_eq!(block_on(read).unwrap().bytes, expected, "layer {layer}");
    }
    let ones: Vec<u8> = (0..SIDE * SIDE).flat_map(|_| 1f32.to_ne_bytes()).collect();
    assert_eq!(block_on(single_read).unwrap().bytes, ones);
}

#[test]
fn workgroup_memory_and_runtime_sized_arrays_work() {
    let device = device();
    let shader = device.create_shader(&WORKGROUP).unwrap();
    let pipeline = |entry| {
        device
            .create_compute_pipeline(&ComputePipelineDesc {
                label: None,
                shader: &shader,
                entry,
            })
            .unwrap()
    };
    let (reverse, publish) = (pipeline("reverse"), pipeline("publish"));
    let published = device
        .create_texture(&TextureDesc::new(
            Extent::new(129, 1),
            TextureFormat::R32Float,
            TextureUsage::STORAGE,
        ))
        .unwrap();
    let values: Vec<u32> = (0..192).map(|value| value * 3 + 1).collect();
    let bytes: Vec<u8> = values
        .iter()
        .flat_map(|value| value.to_ne_bytes())
        .collect();
    let input = buffer(
        &device,
        bytes.len() as u64,
        BufferUsage::STORAGE,
        Some(&bytes),
    );
    let output = buffer(&device, 4 + 128 * 4, BufferUsage::STORAGE, None);
    let mut frame = device.begin_frame_on_default_queue().unwrap();
    {
        let mut pass = frame.compute_pass().unwrap();
        pass.set_pipeline(&reverse).unwrap();
        pass.set_buffer(0, &input, 256).unwrap();
        pass.set_buffer(1, &output, 0).unwrap();
        pass.dispatch([2, 1, 1]).unwrap();
        pass.set_pipeline(&publish).unwrap();
        pass.set_buffer(1, &output, 0).unwrap();
        pass.set_texture(2, &published).unwrap();
        pass.dispatch([129, 1, 1]).unwrap();
    }
    frame.submit().unwrap();
    let words: Vec<u32> = device
        .read_texture_blocking(&published, TextureRegion::whole(&published))
        .unwrap()
        .bytes
        .chunks(4)
        .map(|word| f32::from_ne_bytes(word.try_into().unwrap()) as u32)
        .collect();
    assert_eq!(words[0], 128 * 1000 + 128);
    for (index, word) in words[1..].iter().enumerate() {
        let group = index as u32 / 64;
        let source = 64 + group * 64 + (63 - index as u32 % 64);
        assert_eq!(
            *word,
            values[source as usize] * (group + 2),
            "value {index}"
        );
    }
}
