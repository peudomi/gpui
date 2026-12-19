//! Shader precompilation for application build scripts.
//!
//! ```ignore
//! // build.rs
//! gpui_native_gpu::build::compile_shaders(&[("mesh", "shaders/mesh.wgsl")]);
//! // src/main.rs
//! include!(concat!(env!("OUT_DIR"), "/gpui_native_gpu_shaders.rs"));
//! ```

#![allow(clippy::disallowed_methods, reason = "build scripts are exempt")]

use crate::shader::ParsedShader;
use std::{
    env,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const SHADERS_DIR_VAR: &str = "GPUI_NATIVE_GPU_SHADERS_DIR";
const NAGA_VERSION: &str = "31";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Platform {
    MacOs,
    Ios,
    IosSimulator,
    Windows,
    Other,
}

impl Platform {
    fn from_env() -> Self {
        let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
        let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
        let abi = env::var("CARGO_CFG_TARGET_ABI").unwrap_or_default();
        match os.as_str() {
            "macos" => Self::MacOs,
            "ios" if target_env == "sim" || abi == "sim" => Self::IosSimulator,
            "ios" => Self::Ios,
            "windows" => Self::Windows,
            _ => Self::Other,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Ios => "ios",
            Self::IosSimulator => "ios-sim",
            Self::Windows => "windows",
            Self::Other => "other",
        }
    }
}

/// Validates each `(name, wgsl_path)` shader, compiles it for the target and writes
/// `$OUT_DIR/gpui_native_gpu_shaders.rs` with one `ShaderSource` constant per shader,
/// named after it in upper case. Panics on any failure, as build scripts report errors.
pub fn compile_shaders(shaders: &[(&str, &str)]) {
    println!("cargo:rerun-if-env-changed={SHADERS_DIR_VAR}");
    println!("cargo:rerun-if-env-changed=GPUI_FXC_PATH");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set"));
    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set"));
    let package = env::var("CARGO_PKG_NAME").expect("CARGO_PKG_NAME is set");
    let release = env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_none();
    let platform = Platform::from_env();

    let mut generated = String::new();
    for &(name, path) in shaders {
        let path = manifest_dir.join(path);
        println!("cargo:rerun-if-changed={}", path.display());
        let wgsl = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("reading {}: {error}", path.display()));
        let parsed = ParsedShader::new(name, &wgsl).unwrap_or_else(|error| panic!("{error}"));
        let wgsl_copy = out_dir.join(format!("{name}.wgsl"));
        fs::write(&wgsl_copy, &wgsl)
            .unwrap_or_else(|error| panic!("writing {}: {error}", wgsl_copy.display()));
        let digest = shader_digest(platform, &wgsl, &parsed);
        let binaries = match platform {
            Platform::Other => Vec::new(),
            _ => binaries(
                platform, name, &parsed, &out_dir, &package, &digest, release,
            ),
        };
        let mut list = String::new();
        for (entry, file) in &binaries {
            write!(
                list,
                "({entry:?}, include_bytes!({:?})),",
                file.display().to_string()
            )
            .unwrap();
        }
        writeln!(
            generated,
            "pub const {}: ::gpui_native_gpu::ShaderSource = ::gpui_native_gpu::ShaderSource::new({name:?}, include_str!({:?}), &[{list}]);",
            name.to_uppercase(),
            wgsl_copy.display().to_string(),
        )
        .unwrap();
    }
    let output = out_dir.join("gpui_native_gpu_shaders.rs");
    fs::write(&output, generated)
        .unwrap_or_else(|error| panic!("writing {}: {error}", output.display()));
}

fn binaries(
    platform: Platform,
    name: &str,
    parsed: &ParsedShader,
    out_dir: &Path,
    package: &str,
    digest: &str,
    release: bool,
) -> Vec<(String, PathBuf)> {
    if let Some(dir) = env::var_os(SHADERS_DIR_VAR) {
        return import_binaries(
            platform,
            name,
            parsed,
            &Path::new(&dir).join(package),
            out_dir,
            digest,
        );
    }
    let compiled = match platform {
        Platform::MacOs | Platform::Ios | Platform::IosSimulator if cfg!(target_os = "macos") => {
            Some(compile_metallib(platform, name, parsed, out_dir))
        }
        Platform::Windows if cfg!(windows) => Some(compile_dxbc(name, parsed, out_dir)),
        _ => None,
    };
    match compiled {
        Some(binaries) => {
            fs::write(
                out_dir.join(format!("{name}.sha256")),
                format!("{digest}\n"),
            )
            .unwrap();
            binaries
        }
        None if release => panic!(
            "shader {name}: release builds for {} need precompiled binaries. This host can't \
             compile them; set {SHADERS_DIR_VAR} to a directory with {package}/{name}.* and \
             {package}/{name}.sha256 (digest {digest}) from a build on the target's host",
            platform.name()
        ),
        None => Vec::new(),
    }
}

fn binary_files(platform: Platform, name: &str, parsed: &ParsedShader) -> Vec<(String, String)> {
    match platform {
        Platform::Windows => parsed
            .module
            .entry_points
            .iter()
            .map(|point| (point.name.clone(), format!("{name}.{}.cso", point.name)))
            .collect(),
        _ => vec![(String::new(), format!("{name}.metallib"))],
    }
}

fn import_binaries(
    platform: Platform,
    name: &str,
    parsed: &ParsedShader,
    dir: &Path,
    out_dir: &Path,
    digest: &str,
) -> Vec<(String, PathBuf)> {
    println!("cargo:rerun-if-changed={}", dir.display());
    let digest_path = dir.join(format!("{name}.sha256"));
    let found = fs::read_to_string(&digest_path)
        .unwrap_or_else(|error| panic!("reading {}: {error}", digest_path.display()));
    assert_eq!(
        found.trim(),
        digest,
        "precompiled shader {name} in {} is stale",
        dir.display()
    );
    binary_files(platform, name, parsed)
        .into_iter()
        .map(|(entry, file)| {
            let destination = out_dir.join(&file);
            fs::copy(dir.join(&file), &destination)
                .unwrap_or_else(|error| panic!("copying {file} from {}: {error}", dir.display()));
            (entry, destination)
        })
        .collect()
}

fn compile_metallib(
    platform: Platform,
    name: &str,
    parsed: &ParsedShader,
    out_dir: &Path,
) -> Vec<(String, PathBuf)> {
    let (source, _) = parsed
        .to_msl()
        .unwrap_or_else(|error| panic!("shader {name}: {error}"));
    let (sdk, minimum) = match platform {
        Platform::MacOs => ("macosx", "-mmacosx-version-min=12.0"),
        Platform::IosSimulator => ("iphonesimulator", "-mios-simulator-version-min=15.0"),
        _ => ("iphoneos", "-mios-version-min=15.0"),
    };
    let metal = out_dir.join(format!("{name}.metal"));
    let air = out_dir.join(format!("{name}.air"));
    let metallib = out_dir.join(format!("{name}.metallib"));
    fs::write(&metal, source).unwrap();
    run(
        Command::new("xcrun")
            .current_dir(out_dir)
            .args([
                "-sdk",
                sdk,
                "metal",
                "-gline-tables-only",
                "-fno-fast-math",
                minimum,
                "-c",
            ])
            .arg(&metal)
            .arg("-o")
            .arg(&air),
        name,
    );
    run(
        Command::new("xcrun")
            .current_dir(out_dir)
            .args(["-sdk", sdk, "metallib"])
            .arg(&air)
            .arg("-o")
            .arg(&metallib),
        name,
    );
    fs::remove_file(&air).ok();
    vec![(String::new(), metallib)]
}

fn compile_dxbc(name: &str, parsed: &ParsedShader, out_dir: &Path) -> Vec<(String, PathBuf)> {
    let (source, names) = parsed
        .to_hlsl()
        .unwrap_or_else(|error| panic!("shader {name}: {error}"));
    let hlsl = out_dir.join(format!("{name}.hlsl"));
    fs::write(&hlsl, source).unwrap();
    let fxc = find_fxc();
    let files = binary_files(Platform::Windows, name, parsed);
    parsed
        .module
        .entry_points
        .iter()
        .zip(files)
        .map(|(point, (entry, file))| {
            let profile = match point.stage {
                naga::ShaderStage::Vertex => "vs_5_0",
                naga::ShaderStage::Fragment => "ps_5_0",
                naga::ShaderStage::Compute => "cs_5_0",
                _ => panic!("shader {name}: unsupported stage {:?}", point.stage),
            };
            let translated = &names
                .iter()
                .find(|(wgsl, _)| *wgsl == point.name)
                .expect("every entry point is translated")
                .1;
            let output = out_dir.join(&file);
            run(
                Command::new(&fxc)
                    .args([
                        "/nologo", "/O3", "/Gis", "/T", profile, "/E", translated, "/Fo",
                    ])
                    .arg(&output)
                    .arg(&hlsl),
                name,
            );
            (entry, output)
        })
        .collect()
}

#[cfg(windows)]
fn find_fxc() -> PathBuf {
    if let Some(path) = env::var_os("GPUI_FXC_PATH").map(PathBuf::from)
        && path.is_file()
    {
        return path;
    }
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let sdk = find_msvc_tools::find_windows_sdk(&target_arch).unwrap_or_else(|| {
        panic!("Failed to find the Windows SDK. Set GPUI_FXC_PATH to the location of fxc.exe.")
    });
    sdk.path()
        .map(|directory| directory.join("fxc.exe"))
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            panic!(
                "Failed to find fxc.exe in Windows SDK {}. Set GPUI_FXC_PATH to its location.",
                sdk.sdk_version()
            )
        })
}

#[cfg(not(windows))]
fn find_fxc() -> PathBuf {
    unreachable!("DXBC is compiled only on Windows hosts")
}

fn run(command: &mut Command, name: &str) {
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("shader {name}: running {command:?}: {error}"));
    if !output.status.success() {
        panic!(
            "shader {name}: {command:?} failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn shader_digest(platform: Platform, wgsl: &str, parsed: &ParsedShader) -> String {
    let mut input = Vec::new();
    for part in [platform.name(), NAGA_VERSION, env!("CARGO_PKG_VERSION")] {
        input.extend_from_slice(part.as_bytes());
        input.push(0);
    }
    input.extend(wgsl.bytes().filter(|&byte| byte != b'\r'));
    input.push(0);
    for point in &parsed.module.entry_points {
        input.extend_from_slice(point.name.as_bytes());
        input.push(0);
    }
    sha256_hex(&input)
}

fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut padded = input.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&((input.len() as u64) * 8).to_be_bytes());
    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(value);
        }
    }
    state.iter().map(|word| format!("{word:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_digest() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
