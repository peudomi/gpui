use crate::TextureFormat;
use naga::{
    AddressSpace, ResourceBinding, ShaderStage, StorageAccess,
    valid::{Capabilities, ModuleInfo, ValidationFlags, Validator},
};

pub(crate) const VERTEX_BUFFER_TOP: u32 = 30;
#[cfg(any(target_os = "windows", feature = "build"))]
pub(crate) const SAMPLER_INDEX_SPACE: u8 = 7;
#[cfg(any(target_os = "windows", feature = "build"))]
pub(crate) const SPECIAL_CONSTANTS_REGISTER: u32 = 13;
pub(crate) const MAX_VERTEX_BUFFERS: u32 = 8;
pub(crate) const MAX_WORKGROUP_SIZE: [u32; 3] = [1024, 1024, 64];
pub(crate) const MAX_WORKGROUP_INVOCATIONS: u32 = 1024;

/// A WGSL program and, when it was precompiled, its binaries for this target.
///
/// Build scripts produce these with [`crate::build::compile_shaders`]. A source without
/// binaries is translated at runtime when the `runtime_shaders` feature is on.
#[derive(Clone, Copy, Debug)]
pub struct ShaderSource {
    /// A name for error messages.
    pub name: &'static str,
    /// The WGSL source.
    pub wgsl: &'static str,
    /// Compiled code: one `("", metallib)` entry on Apple targets, one DXBC blob per entry
    /// point on Windows. Empty when nothing was precompiled.
    pub binaries: &'static [(&'static str, &'static [u8])],
}

impl ShaderSource {
    /// A shader with precompiled binaries.
    pub const fn new(
        name: &'static str,
        wgsl: &'static str,
        binaries: &'static [(&'static str, &'static [u8])],
    ) -> Self {
        Self {
            name,
            wgsl,
            binaries,
        }
    }

    /// A shader compiled at runtime.
    pub const fn runtime(name: &'static str, wgsl: &'static str) -> Self {
        Self::new(name, wgsl, &[])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BindingKind {
    Uniform,
    Storage {
        writable: bool,
    },
    Texture,
    StorageTexture {
        format: TextureFormat,
        read_write: bool,
    },
    Sampler,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Binding {
    pub(crate) binding: u32,
    pub(crate) kind: BindingKind,
    pub(crate) metal_slot: u32,
    pub(crate) hlsl_register: u32,
    pub(crate) vertex: bool,
    pub(crate) fragment: bool,
    pub(crate) compute: bool,
    pub(crate) arrayed: bool,
    pub(crate) size_index: Option<u32>,
}

pub(crate) struct ParsedShader {
    pub(crate) module: naga::Module,
    pub(crate) info: ModuleInfo,
    pub(crate) bindings: Vec<Binding>,
    pub(crate) sizes: Option<BufferSizes>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct BufferSizes {
    pub(crate) metal_slot: u32,
    pub(crate) count: u32,
}

impl ParsedShader {
    pub(crate) fn new(name: &str, wgsl: &str) -> Result<Self, String> {
        let module = naga::front::wgsl::parse_str(wgsl)
            .map_err(|error| error.emit_to_string_with_path(wgsl, name))?;
        let info = Validator::new(ValidationFlags::all(), Capabilities::empty())
            .validate(&module)
            .map_err(|error| error.emit_to_string_with_path(wgsl, name))?;
        let (bindings, sizes) = assign_bindings(&module, &info)?;
        Ok(Self {
            module,
            info,
            bindings,
            sizes,
        })
    }

    pub(crate) fn binding(&self, binding: u32) -> Option<&Binding> {
        self.bindings.iter().find(|entry| entry.binding == binding)
    }

    pub(crate) fn stage(&self, entry: &str) -> Option<ShaderStage> {
        self.module
            .entry_points
            .iter()
            .find(|point| point.name == entry)
            .map(|point| point.stage)
    }

    pub(crate) fn workgroup_size(&self, entry: &str) -> Result<[u32; 3], String> {
        let point = self
            .module
            .entry_points
            .iter()
            .find(|point| point.name == entry && point.stage == ShaderStage::Compute)
            .ok_or_else(|| format!("no compute entry point named {entry}"))?;
        let size = point.workgroup_size;
        if point.workgroup_size_overrides.is_some()
            || size
                .iter()
                .zip(MAX_WORKGROUP_SIZE)
                .any(|(size, max)| *size > max)
            || size.iter().product::<u32>() > MAX_WORKGROUP_INVOCATIONS
        {
            return Err(format!(
                "{entry}: @workgroup_size {size:?} must be constant, at most {MAX_WORKGROUP_SIZE:?} \
                 and {MAX_WORKGROUP_INVOCATIONS} invocations"
            ));
        }
        Ok(size)
    }

    pub(crate) fn workgroup_memory(&self, entry: &str) -> Vec<u64> {
        let Some(index) = self
            .module
            .entry_points
            .iter()
            .position(|point| point.name == entry)
        else {
            return Vec::new();
        };
        let used = self.info.get_entry_point(index);
        self.module
            .global_variables
            .iter()
            .filter(|(handle, global)| {
                global.space == AddressSpace::WorkGroup && !used[*handle].is_empty()
            })
            .map(|(_, global)| {
                u64::from(
                    self.module.types[global.ty]
                        .inner
                        .size(self.module.to_ctx()),
                )
                .next_multiple_of(16)
            })
            .collect()
    }

    pub(crate) fn read_write_storage_formats(&self) -> impl Iterator<Item = TextureFormat> + '_ {
        self.bindings
            .iter()
            .filter_map(|binding| match binding.kind {
                BindingKind::StorageTexture {
                    format,
                    read_write: true,
                } => Some(format),
                _ => None,
            })
    }

    #[cfg(any(target_os = "macos", target_os = "ios", feature = "build"))]
    pub(crate) fn to_msl(&self) -> Result<(String, Vec<(String, String)>), String> {
        use naga::back::msl;

        let mut resources = msl::BindingMap::new();
        for binding in &self.bindings {
            let slot = binding.metal_slot as u8;
            let target = match binding.kind {
                BindingKind::Uniform | BindingKind::Storage { .. } => msl::BindTarget {
                    buffer: Some(slot),
                    ..Default::default()
                },
                BindingKind::Texture | BindingKind::StorageTexture { .. } => msl::BindTarget {
                    texture: Some(slot),
                    ..Default::default()
                },
                BindingKind::Sampler => msl::BindTarget {
                    sampler: Some(msl::BindSamplerTarget::Resource(slot)),
                    ..Default::default()
                },
            };
            resources.insert(resource(binding.binding), target);
        }
        let entry_resources = msl::EntryPointResources {
            resources,
            immediates_buffer: None,
            sizes_buffer: self.sizes.map(|sizes| sizes.metal_slot as u8),
        };
        let options = msl::Options {
            lang_version: (2, 4),
            per_entry_point_map: self
                .module
                .entry_points
                .iter()
                .map(|point| (point.name.clone(), entry_resources.clone()))
                .collect(),
            fake_missing_bindings: false,
            zero_initialize_workgroup_memory: false,
            ..Default::default()
        };
        let pipeline_options = msl::PipelineOptions {
            vertex_pulling_transform: false,
            ..Default::default()
        };
        let (source, translation) =
            msl::write_string(&self.module, &self.info, &options, &pipeline_options)
                .map_err(|error| format!("translating to MSL: {error}"))?;
        let names = self.entry_names(translation.entry_point_names)?;
        Ok((source, names))
    }

    #[cfg(any(target_os = "windows", feature = "build"))]
    pub(crate) fn to_hlsl(&self) -> Result<(String, Vec<(String, String)>), String> {
        use naga::back::hlsl;

        let uniforms = self
            .bindings
            .iter()
            .filter(|binding| binding.kind == BindingKind::Uniform)
            .count() as u32;
        if uniforms > SPECIAL_CONSTANTS_REGISTER {
            return Err(format!(
                "{uniforms} uniform bindings, Direct3D 11 takes at most {SPECIAL_CONSTANTS_REGISTER}"
            ));
        }
        let mut binding_map = hlsl::BindingMap::new();
        for binding in &self.bindings {
            binding_map.insert(
                resource(binding.binding),
                hlsl::BindTarget {
                    register: binding.hlsl_register,
                    ..Default::default()
                },
            );
        }
        let mut sampler_buffer_binding_map = hlsl::SamplerIndexBufferBindingMap::default();
        sampler_buffer_binding_map.insert(
            hlsl::SamplerIndexBufferKey { group: 0 },
            hlsl::BindTarget {
                space: SAMPLER_INDEX_SPACE,
                register: 0,
                ..Default::default()
            },
        );
        let options = hlsl::Options {
            shader_model: hlsl::ShaderModel::V5_0,
            binding_map,
            sampler_buffer_binding_map,
            special_constants_binding: Some(hlsl::BindTarget {
                register: SPECIAL_CONSTANTS_REGISTER,
                ..Default::default()
            }),
            fake_missing_bindings: false,
            zero_initialize_workgroup_memory: false,
            ..Default::default()
        };
        let mut source = String::new();
        let reflection = hlsl::Writer::new(&mut source, &options, &Default::default())
            .write(&self.module, &self.info, None)
            .map_err(|error| format!("translating to HLSL: {error}"))?;
        let names = self.entry_names(reflection.entry_point_names)?;
        Ok((rewrite_for_shader_model_5(&source)?, names))
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        feature = "build"
    ))]
    fn entry_names<E: std::fmt::Display>(
        &self,
        translated: Vec<Result<String, E>>,
    ) -> Result<Vec<(String, String)>, String> {
        self.module
            .entry_points
            .iter()
            .zip(translated)
            .map(|(point, name)| {
                name.map(|name| (point.name.clone(), name))
                    .map_err(|error| format!("translating {}: {error}", point.name))
            })
            .collect()
    }
}

#[cfg(any(target_os = "windows", feature = "build"))]
fn rewrite_for_shader_model_5(hlsl: &str) -> Result<String, String> {
    use std::fmt::Write as _;

    const HEAPS: [&str; 3] = [
        "SamplerState nagaSamplerHeap[2048]: register(s0, space0);",
        "SamplerComparisonState nagaComparisonSamplerHeap[2048]: register(s0, space1);",
        "StructuredBuffer<uint> nagaGroup0SamplerIndexArray : register(t0, space7);",
    ];
    let special = format!(
        "ConstantBuffer<NagaConstants> _NagaConstants: register(b{SPECIAL_CONSTANTS_REGISTER});"
    );
    let mut output = String::with_capacity(hlsl.len());
    for line in hlsl.lines() {
        if HEAPS.contains(&line) {
            continue;
        }
        if line == special {
            writeln!(
                output,
                "cbuffer NagaConstantsBlock : register(b{SPECIAL_CONSTANTS_REGISTER}) {{ NagaConstants _NagaConstants; }}"
            )
            .unwrap();
            continue;
        }
        let rewritten = [
            ("SamplerState", "nagaSamplerHeap"),
            ("SamplerComparisonState", "nagaComparisonSamplerHeap"),
        ]
        .into_iter()
        .find_map(|(ty, heap)| {
            let rest = line
                .strip_prefix("static const ")?
                .strip_prefix(ty)?
                .strip_prefix(' ')?;
            let (name, index) = rest.split_once(" = ")?;
            let index = index
                .strip_prefix(heap)?
                .strip_prefix("[nagaGroup0SamplerIndexArray[")?
                .strip_suffix("]];")?;
            index.parse::<u32>().ok()?;
            Some(format!("{ty} {name} : register(s{index});"))
        });
        match rewritten {
            Some(line) => output.push_str(&line),
            None if line.contains("nagaSamplerHeap")
                || line.contains("nagaComparisonSamplerHeap")
                || line.contains("nagaGroup0SamplerIndexArray") =>
            {
                return Err(format!("unexpected sampler heap use in HLSL: {line}"));
            }
            None => output.push_str(line),
        }
        output.push('\n');
    }
    Ok(output)
}

fn resource(binding: u32) -> ResourceBinding {
    ResourceBinding { group: 0, binding }
}

fn assign_bindings(
    module: &naga::Module,
    info: &ModuleInfo,
) -> Result<(Vec<Binding>, Option<BufferSizes>), String> {
    let mut bindings = Vec::new();
    let mut sized = 0;
    for (handle, global) in module.global_variables.iter() {
        let Some(resource) = &global.binding else {
            continue;
        };
        if resource.group != 0 {
            return Err(format!(
                "{}: only @group(0) is supported",
                global.name.as_deref().unwrap_or("binding")
            ));
        }
        let kind = match global.space {
            AddressSpace::Uniform => BindingKind::Uniform,
            AddressSpace::Storage { access } => BindingKind::Storage {
                writable: access.contains(StorageAccess::STORE),
            },
            AddressSpace::Handle => match module.types[global.ty].inner {
                naga::TypeInner::Sampler { .. } => BindingKind::Sampler,
                naga::TypeInner::Image { dim, .. } if dim != naga::ImageDimension::D2 => {
                    return Err(format!(
                        "{}: only 2D textures are supported",
                        global.name.as_deref().unwrap_or("binding")
                    ));
                }
                naga::TypeInner::Image {
                    class: naga::ImageClass::Storage { format, access },
                    ..
                } => BindingKind::StorageTexture {
                    format: storage_format(format).ok_or_else(|| {
                        format!(
                            "{}: storage format {format:?} is not supported",
                            global.name.as_deref().unwrap_or("binding")
                        )
                    })?,
                    read_write: access.contains(StorageAccess::LOAD | StorageAccess::STORE),
                },
                naga::TypeInner::Image { .. } => BindingKind::Texture,
                _ => return Err("unsupported handle binding".into()),
            },
            _ => continue,
        };
        let used_by = |stage| {
            module
                .entry_points
                .iter()
                .enumerate()
                .any(|(index, point)| {
                    point.stage == stage && !info.get_entry_point(index)[handle].is_empty()
                })
        };
        bindings.push(Binding {
            binding: resource.binding,
            kind,
            metal_slot: 0,
            hlsl_register: 0,
            vertex: used_by(ShaderStage::Vertex),
            fragment: used_by(ShaderStage::Fragment),
            compute: used_by(ShaderStage::Compute),
            arrayed: matches!(
                module.types[global.ty].inner,
                naga::TypeInner::Image { arrayed: true, .. }
            ),
            size_index: module.types[global.ty]
                .inner
                .needs_host_buffer_byte_size(&module.types)
                .then(|| {
                    sized += 1;
                    sized - 1
                }),
        });
    }
    bindings.sort_by_key(|binding| binding.binding);

    let mut metal = [0u32; 3];
    let mut hlsl = [0u32; 4];
    for binding in &mut bindings {
        let metal_class = match binding.kind {
            BindingKind::Uniform | BindingKind::Storage { .. } => 0,
            BindingKind::Texture | BindingKind::StorageTexture { .. } => 1,
            BindingKind::Sampler => 2,
        };
        binding.metal_slot = metal[metal_class];
        metal[metal_class] += 1;
        let hlsl_class = match binding.kind {
            BindingKind::Uniform => 0,
            BindingKind::Texture | BindingKind::Storage { writable: false } => 1,
            BindingKind::StorageTexture { .. } | BindingKind::Storage { writable: true } => 2,
            BindingKind::Sampler => 3,
        };
        binding.hlsl_register = hlsl[hlsl_class];
        hlsl[hlsl_class] += 1;
    }
    let sizes = (sized > 0).then(|| BufferSizes {
        metal_slot: metal[0],
        count: sized,
    });
    let used = metal[0] + u32::from(sizes.is_some());
    if used > VERTEX_BUFFER_TOP + 1 - MAX_VERTEX_BUFFERS {
        return Err(format!(
            "{used} buffer bindings, counting array lengths, leave no room for vertex buffers"
        ));
    }
    Ok((bindings, sizes))
}

fn storage_format(format: naga::StorageFormat) -> Option<TextureFormat> {
    Some(match format {
        naga::StorageFormat::Rgba8Unorm => TextureFormat::Rgba8Unorm,
        naga::StorageFormat::R32Float => TextureFormat::R32Float,
        naga::StorageFormat::Rgba16Float => TextureFormat::Rgba16Float,
        naga::StorageFormat::Rgba32Float => TextureFormat::Rgba32Float,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "
        struct Camera { view_proj: mat4x4<f32> }
        @group(0) @binding(3) var<uniform> camera: Camera;
        @group(0) @binding(1) var paint: texture_2d<f32>;
        @group(0) @binding(2) var paint_sampler: sampler;
        @group(0) @binding(0) var<uniform> tint: vec4<f32>;
        struct Out { @builtin(position) position: vec4<f32>, @location(0) uv: vec2<f32> }
        @vertex fn vs(@location(0) position: vec3<f32>, @location(1) uv: vec2<f32>) -> Out {
            return Out(camera.view_proj * vec4<f32>(position, 1.0), uv);
        }
        @fragment fn fs(input: Out) -> @location(0) vec4<f32> {
            return textureSample(paint, paint_sampler, input.uv) * tint;
        }
    ";

    #[test]
    fn assigns_slots_by_kind_in_binding_order() {
        let shader = ParsedShader::new("test", SOURCE).unwrap();
        let slots: Vec<_> = shader
            .bindings
            .iter()
            .map(|binding| (binding.binding, binding.metal_slot, binding.hlsl_register))
            .collect();
        assert_eq!(slots, [(0, 0, 0), (1, 0, 0), (2, 0, 0), (3, 1, 1)]);
        let camera = shader.binding(3).unwrap();
        assert!(camera.vertex && !camera.fragment);
        let tint = shader.binding(0).unwrap();
        assert!(!tint.vertex && tint.fragment);
    }

    #[test]
    fn rejects_other_groups() {
        let error = ParsedShader::new(
            "test",
            "@group(1) @binding(0) var<uniform> value: vec4<f32>;
             @fragment fn fs() -> @location(0) vec4<f32> { return value; }",
        )
        .err()
        .unwrap();
        assert!(error.contains("@group(0)"), "{error}");
    }

    #[test]
    fn reflects_compute_entries_and_storage_textures() {
        let shader = ParsedShader::new(
            "test",
            "@group(0) @binding(0) var canvas: texture_storage_2d<rgba16float, read_write>;
             @group(0) @binding(1) var mask: texture_storage_2d<r32float, write>;
             @compute @workgroup_size(16, 16) fn blend(@builtin(global_invocation_id) id: vec3<u32>) {
                 textureStore(canvas, id.xy, textureLoad(canvas, id.xy));
                 textureStore(mask, id.xy, vec4<f32>(1.0));
             }
             @compute @workgroup_size(64, 32) fn too_big() {}",
        )
        .unwrap();
        assert_eq!(shader.workgroup_size("blend").unwrap(), [16, 16, 1]);
        assert!(shader.workgroup_size("too_big").is_err());
        assert!(shader.workgroup_size("missing").is_err());
        assert_eq!(
            shader.read_write_storage_formats().collect::<Vec<_>>(),
            [TextureFormat::Rgba16Float]
        );
        let canvas = shader.binding(0).unwrap();
        assert!(canvas.compute && !canvas.fragment);
        assert_eq!(
            canvas.kind,
            BindingKind::StorageTexture {
                format: TextureFormat::Rgba16Float,
                read_write: true
            }
        );
        assert_eq!((canvas.metal_slot, canvas.hlsl_register), (0, 0));
        assert_eq!(shader.binding(1).unwrap().hlsl_register, 1);

        let error = ParsedShader::new(
            "test",
            "@group(0) @binding(0) var output: texture_storage_2d<rg32float, write>;
             @compute @workgroup_size(1) fn main() { textureStore(output, vec2<u32>(), vec4<f32>()); }",
        )
        .err()
        .unwrap();
        assert!(error.contains("not supported"), "{error}");
    }

    #[cfg(any(target_os = "windows", feature = "build"))]
    #[test]
    fn hlsl_binds_samplers_to_registers() {
        let shader = ParsedShader::new("test", SOURCE).unwrap();
        let (hlsl, _) = shader.to_hlsl().unwrap();
        assert!(!hlsl.contains("naga"), "{hlsl}");
        assert!(
            hlsl.contains("SamplerState paint_sampler : register(s0);"),
            "{hlsl}"
        );
        assert!(
            hlsl.contains("register(t0)") && hlsl.contains("register(b1)"),
            "{hlsl}"
        );
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    #[test]
    fn msl_uses_assigned_slots() {
        let shader = ParsedShader::new("test", SOURCE).unwrap();
        let (msl, names) = shader.to_msl().unwrap();
        assert!(msl.contains("[[buffer(1)]]"), "{msl}");
        assert!(msl.contains("[[sampler(0)]]"), "{msl}");
        assert_eq!(names.len(), 2);
    }

    const SIZED: &str = "
        var<workgroup> tile: array<u32, 5>;
        @group(0) @binding(0) var<storage, read> input: array<u32>;
        @group(0) @binding(1) var<uniform> scale: vec4<u32>;
        @compute @workgroup_size(5)
        fn main(@builtin(local_invocation_index) i: u32) {
            tile[i] = input[i] * scale.x + arrayLength(&input);
        }
    ";

    #[test]
    fn reflects_workgroup_memory_and_array_lengths() {
        let shader = ParsedShader::new("test", SIZED).unwrap();
        assert_eq!(shader.workgroup_memory("main"), vec![32]);
        assert_eq!(shader.binding(0).unwrap().size_index, Some(0));
        assert_eq!(shader.binding(1).unwrap().size_index, None);
        let sizes = shader.sizes.unwrap();
        assert_eq!((sizes.metal_slot, sizes.count), (2, 1));
    }

    #[cfg(any(target_os = "windows", feature = "build"))]
    #[test]
    fn hlsl_translates_runtime_sized_arrays() {
        let (hlsl, _) = ParsedShader::new("test", SIZED).unwrap().to_hlsl().unwrap();
        assert!(hlsl.contains("GetDimensions"), "{hlsl}");
    }
}
