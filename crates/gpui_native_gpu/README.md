# gpui_native_gpu

A thin GPU layer on the native renderer of a GPUI window. Applications render
and compute into textures on the window's own device and queue, register them
with `Texture::import`, and draw them with `Window::paint_shader`, without
copying pixels through the CPU.

It covers render pipelines with several color targets, depth and 4x MSAA,
compute pipelines with storage buffers and storage textures (read-write where
`Capabilities::read_write_storage_textures` says so), and texture reads:
`GpuDevice::read_texture_blocking`, and `ReadFuture`s from
`GpuDevice::read_texture` and `Frame::read_texture` that finish when the GPU
has copied the texels, even while no window draws. Read results keep the
texture's format with packed rows, top to bottom.

| Platform | Backend |
| --- | --- |
| macOS, iOS | Metal |
| Windows | Direct3D 11 (stub, returns `GpuError::Unsupported`) |
| Others | stub |

## Shaders

Write each shader once in WGSL, using bind group 0 only. In the application's
build script:

```rust
fn main() {
    gpui_native_gpu::build::compile_shaders(&[("mesh", "shaders/mesh.wgsl")]);
}
```

with `gpui_native_gpu` in `[build-dependencies]` and the `build` feature on,
then include the generated constants:

```rust
include!(concat!(env!("OUT_DIR"), "/gpui_native_gpu_shaders.rs"));
```

The build translates each shader with naga and compiles it for the target:
`metallib` with `xcrun` when building on macOS, DXBC with `fxc` when building
on Windows (`GPUI_FXC_PATH` overrides the compiler). To build for a target the
host cannot compile for, set `GPUI_NATIVE_GPU_SHADERS_DIR` to a directory of
precompiled shaders with their `.sha256` digests. Debug builds without
binaries fall back to translating at runtime with the `runtime_shaders`
feature; release builds without them panic.

## Queues

A texture or buffer belongs to the queue that first uses it. Render a texture
shown in a window with `GpuDevice::begin_frame(window)` during that window's
paint; using it from another queue returns `GpuError::QueueMismatch`.
