struct Output {
    lengths: u32,
    values: array<u32>,
}

var<workgroup> tile: array<u32, 64>;
var<workgroup> scale: u32;

@group(0) @binding(0) var<storage, read> input: array<u32>;
@group(0) @binding(1) var<storage, read_write> output: Output;

@compute @workgroup_size(64, 1, 1)
fn reverse(@builtin(local_invocation_index) local: u32, @builtin(workgroup_id) group: vec3<u32>) {
    let index = group.x * 64u + local;
    tile[local] = input[index];
    if local == 0u {
        scale = group.x + 2u;
    }
    workgroupBarrier();
    output.values[index] = tile[63u - local] * scale;
    if index == 0u {
        output.lengths = arrayLength(&input) * 1000u + arrayLength(&output.values);
    }
}

@group(0) @binding(2) var published: texture_storage_2d<r32float, write>;

@compute @workgroup_size(1, 1, 1)
fn publish(@builtin(global_invocation_id) id: vec3<u32>) {
    var word = output.lengths;
    if id.x > 0u {
        word = output.values[id.x - 1u];
    }
    textureStore(published, vec2<i32>(i32(id.x), 0), vec4<f32>(f32(word)));
}
