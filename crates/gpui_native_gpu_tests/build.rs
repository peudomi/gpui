fn main() {
    gpui_native_gpu::build::compile_shaders(&[
        ("mesh", "shaders/mesh.wgsl"),
        ("textured", "shaders/textured.wgsl"),
    ]);
}
