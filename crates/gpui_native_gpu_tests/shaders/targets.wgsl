struct Targets {
    @location(0) color: vec4<f32>,
    @location(1) column: f32,
}

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4<f32>(corner * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> Targets {
    return Targets(vec4<f32>(0.25, 0.5, 0.75, 1.0), position.x);
}
