# gpui_native_gpu

A thin GPU layer on the native renderer of a GPUI window. Applications render
and compute into textures on the window's own device and queue, register them
with `Texture::import`, and draw them with `Window::paint_shader`, without
copying pixels through the CPU.

It covers render pipelines with several color targets, depth and 4x MSAA,
compute pipelines with workgroup memory, storage buffers (including
runtime-sized arrays and `arrayLength`) and 2D or 2D array storage textures
(read-write `R32Float` on Metal tier 1 devices and up, other formats where
`Capabilities::read_write_storage_textures` says so; a one-layer texture also
binds as an array), and texture reads:
`GpuDevice::read_texture_blocking`, and `ReadFuture`s from
`GpuDevice::read_texture` and `Frame::read_texture` that finish when the GPU
has copied the texels, even while no window draws. Read results keep the
texture's format with packed rows, top to bottom. The copy buffers of reads are pooled
and reused, up to 64 MiB per device.

Frames start on a window's queue with `GpuDevice::begin_frame(window)`, or
without the window from a `Queue` taken earlier with `GpuDevice::window_queue`.
A resource is used only on the queue that first used it.

| Platform | Backend |
| --- | --- |
| macOS, iOS | Metal |
| Windows | Direct3D 11 |
| Others | stub |

## Direct3D 11

A device has one queue, its immediate context. Frames record on a deferred
context and run on the immediate context at `submit`, which restores the
state GPUI's renderer set. Reads finish when an event query says the copy is
done; `ReadFuture`s poll it on the thread that submitted, so await them on
that thread. Compute needs feature level 11_0. Storage buffer offsets are
multiples of 16, uniforms bound at an offset are copied into a constant buffer
of their own, and render passes take sampled textures and read-only storage
buffers only. Read-write storage textures other than `R32Float` need typed UAV
loads (`Capabilities::read_write_storage_textures`), and a shader uses at most
13 uniform bindings.

## Viewports

`ViewportTarget` holds what a 3D viewport renders into: a 4x multisampled
color and depth attachment, which take no memory where the device supports
it, and the single-sample texture the window shows. Textures grow in steps of
256 pixels, so resizing a window rarely recreates them; the image is the
top-left `size()` pixels (`uv_scale()` for sampled coordinates).
`render` clears, runs the draw calls on a pass limited to the image and leaves
the image in the shown texture. On GPUs whose attachments take memory (or with
`ViewportAttachments::Shared`), targets drawn on one queue share multisampled
color, depth and a resolve texture as large as the largest of them and copy
their own area out, instead of each holding its own. `texture_id(window)`
registers the shown texture again after `resize` recreated it, releasing the
old registration. Each window needs its own target.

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
on Windows (`GPUI_FXC_PATH`, else the Windows SDK's `fxc.exe`). To build for a target the
host cannot compile for, set `GPUI_NATIVE_GPU_SHADERS_DIR` to a directory of
precompiled shaders with their `.sha256` digests. Debug builds without
binaries fall back to translating at runtime with the `runtime_shaders`
feature; release builds without them panic.

## Queues

A texture or buffer belongs to the queue that first uses it. Render a texture
shown in a window with `GpuDevice::begin_frame(window)` during that window's
paint; using it from another queue returns `GpuError::QueueMismatch`.
