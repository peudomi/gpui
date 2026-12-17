@group(0) @binding(0) var<uniform> blue: vec4<f32>;
@group(0) @binding(1) var pattern: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(2) var<storage, read_write> counts: array<atomic<u32>, 4>;
@group(0) @binding(3) var report_target: texture_storage_2d<r32float, write>;
@group(0) @binding(4) var canvas: texture_storage_2d<rgba16float, read_write>;

@compute @workgroup_size(8, 8, 1)
fn fill(@builtin(global_invocation_id) id: vec3<u32>) {
    let texel = vec4<f32>(f32(id.x) / 255.0, f32(id.y) / 255.0, blue.x, 1.0);
    textureStore(pattern, vec2<i32>(id.xy), texel);
    atomicAdd(&counts[0], 1u);
}

@compute @workgroup_size(1, 1, 1)
fn report() {
    textureStore(report_target, vec2<i32>(0, 0), vec4<f32>(f32(atomicLoad(&counts[0]))));
}

@compute @workgroup_size(8, 8, 1)
fn double(@builtin(global_invocation_id) id: vec3<u32>) {
    let texel = textureLoad(canvas, vec2<i32>(id.xy));
    textureStore(canvas, vec2<i32>(id.xy), texel * 2.0);
}

@group(0) @binding(5) var layers: texture_storage_2d_array<r32float, read_write>;

@compute @workgroup_size(8, 8, 1)
fn add_layer(@builtin(global_invocation_id) id: vec3<u32>) {
    let texel = textureLoad(layers, vec2<i32>(id.xy), i32(id.z));
    textureStore(layers, vec2<i32>(id.xy), i32(id.z), texel + vec4<f32>(f32(id.z + 1u)));
}
