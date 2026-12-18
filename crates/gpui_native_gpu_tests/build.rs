fn main() {
    gpui_native_gpu::build::compile_shaders(&[
        ("mesh", "shaders/mesh.wgsl"),
        ("textured", "shaders/textured.wgsl"),
        ("compute", "shaders/compute.wgsl"),
        ("targets", "shaders/targets.wgsl"),
        ("workgroup", "shaders/workgroup.wgsl"),
    ]);
}
