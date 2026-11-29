//! What the stage side needs from the system, one set of names on every system: a compositor
//! visual of the stage thread and the surface wgpu makes on it. Every unsafe block of the stage
//! side lives here.

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "the compositor and the Direct3D calls wgpu doesn't wrap"
)]
mod windows;

#[cfg(windows)]
pub(crate) use self::windows::{Visual, surface};
#[cfg(all(test, windows))]
pub(crate) use self::windows::{remove, swap_chain};

/// Without a compositor in this build there is no visual.
#[cfg(not(windows))]
#[derive(Debug)]
pub(crate) struct Visual(());

#[cfg(not(windows))]
impl Visual {
    /// None: this system has no compositor the stage side presents to.
    #[expect(
        dead_code,
        reason = "the stage thread's host, not yet built, makes visuals"
    )]
    pub(crate) fn new() -> Option<Self> {
        None
    }
}

/// None: no visual exists on this system to make a surface on.
#[cfg(not(windows))]
pub(crate) fn surface(_: &wgpu::Instance, _: &Visual) -> Option<wgpu::Surface<'static>> {
    None
}
