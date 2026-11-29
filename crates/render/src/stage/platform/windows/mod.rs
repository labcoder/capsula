//! `DirectComposition`'s visual, the surface wgpu makes on it, the removal check a surface's
//! release makes, the stage thread's wake and wait in `host`, and for tests the Direct3D reads
//! and the removal wgpu doesn't wrap.

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the stage thread, not yet started")
)]
mod host;

use std::fmt;

use windows::{
    Win32::Graphics::DirectComposition::{
        DCompositionCreateDevice2, IDCompositionDesktopDevice, IDCompositionVisual,
        IDCompositionVisual2,
    },
    core::{IUnknown, Interface},
};

#[cfg(test)]
pub(crate) use self::host::probe;
pub(crate) use self::host::{Signal, Timer, dispatch, wait};

/// A live compositor visual of this thread, with the compositor device that made it. It is in
/// no tree, so nothing shows it.
pub(crate) struct Visual {
    _device: IDCompositionDesktopDevice,
    visual: IDCompositionVisual,
}

impl Visual {
    /// A new visual on a compositor device of its own, or none when the compositor refuses.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the stage thread's host, not yet built, makes visuals"
        )
    )]
    pub(crate) fn new() -> Option<Self> {
        // SAFETY: no rendering device is passed, so the compositor device depends on nothing else.
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice2(None::<&IUnknown>) }.ok()?;
        // SAFETY: `device` is a live compositor device that this function owns.
        let visual: IDCompositionVisual2 = unsafe { device.CreateVisual() }.ok()?;
        Some(Self {
            visual: visual.cast().ok()?,
            _device: device,
        })
    }
}

/// Nothing about the visual is the drawing's.
impl fmt::Debug for Visual {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Visual(..)")
    }
}

/// A wgpu surface on `visual`, not yet configured. wgpu keeps its own reference to the visual.
pub(crate) fn surface(
    instance: &wgpu::Instance,
    visual: &Visual,
) -> Option<wgpu::Surface<'static>> {
    let target = wgpu::SurfaceTargetUnsafe::CompositionVisual(visual.visual.as_raw());
    // SAFETY: the pointer is a live IDCompositionVisual, and wgpu adds its own reference to it.
    unsafe { instance.create_surface_unsafe(target) }.ok()
}

/// Whether Direct3D reports `device` removed. A device that isn't Direct3D 12's counts as
/// removed, so a caller that can't tell fails closed.
pub(crate) fn removed(device: &wgpu::Device) -> bool {
    // SAFETY: the hal device is only read for its raw device; wgpu keeps owning both.
    let Some(hal) = (unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }) else {
        return true;
    };
    // SAFETY: takes no arguments and only reads the device's removal state.
    unsafe { hal.raw_device().GetDeviceRemovedReason() }.is_err()
}

/// The swap chain's count of presents and its number of buffers, read through wgpu's Direct3D
/// layer.
#[cfg(test)]
pub(crate) fn swap_chain(surface: &wgpu::Surface<'_>) -> [u32; 2] {
    // SAFETY: the hal surface is only read for its swap chain; wgpu keeps owning both.
    let hal = unsafe { surface.as_hal::<wgpu::hal::api::Dx12>() }.expect("a Direct3D 12 surface");
    let chain = hal.swap_chain().expect("a configured swap chain");
    drop(hal);
    // SAFETY: takes no arguments and reads a count the swap chain keeps.
    let presents = unsafe { chain.GetLastPresentCount() }.expect("a present count");
    // SAFETY: takes no arguments and reads the swap chain's own description.
    let description = unsafe { chain.GetDesc1() }.expect("a description");
    [presents, description.BufferCount]
}

/// Removes `device`'s Direct3D 12 device, as a driver reset would, for this process only.
#[cfg(test)]
pub(crate) fn remove(device: &wgpu::Device) {
    use windows::Win32::Graphics::Direct3D12::ID3D12Device5;
    // SAFETY: the hal device is only read for its raw device; wgpu keeps owning both.
    let hal = unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }.expect("a Direct3D 12 device");
    let raw: ID3D12Device5 = hal
        .raw_device()
        .cast()
        .expect("a device that can be removed");
    drop(hal);
    // SAFETY: takes no arguments and marks only this process's device removed.
    unsafe { raw.RemoveDevice() };
}
