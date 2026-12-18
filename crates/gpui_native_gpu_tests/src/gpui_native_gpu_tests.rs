//! Shaders for the `gpui_native_gpu` tests, compiled by this crate's build script.

#![allow(missing_docs)]

include!(concat!(env!("OUT_DIR"), "/gpui_native_gpu_shaders.rs"));

#[cfg(any(target_os = "macos", target_os = "ios"))]
pub fn device() -> gpui_native_gpu::GpuDevice {
    use objc2_metal::{MTLCreateSystemDefaultDevice, MTLDevice as _};

    let device = MTLCreateSystemDefaultDevice().expect("a Metal device");
    let queue = device.newCommandQueue().expect("a command queue");
    gpui_native_gpu::GpuDevice::from_raw(device, queue).unwrap()
}

#[cfg(target_os = "windows")]
pub fn device() -> gpui_native_gpu::GpuDevice {
    use windows::Win32::{
        Foundation::HMODULE,
        Graphics::{Direct3D::D3D_DRIVER_TYPE_HARDWARE, Direct3D11::*},
    };

    let mut device = None;
    // SAFETY: `device` is a valid out pointer.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
    }
    .expect("a Direct3D 11 device");
    gpui_native_gpu::GpuDevice::from_raw(device.expect("a Direct3D 11 device")).unwrap()
}
