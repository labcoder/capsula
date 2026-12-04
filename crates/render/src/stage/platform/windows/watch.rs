//! A device's marker fence and its wake: what tells the stage thread, asleep, that the device
//! finished what it was handed or is gone, and which of the two (docs/development/render.md).

use windows::Win32::Graphics::Direct3D12::{
    D3D12_FENCE_FLAG_NONE, ID3D12CommandQueue, ID3D12Fence,
};

use super::host::Signal;

/// One Direct3D 12 device's marker fence, the queue it is signalled on and the event that wakes
/// the stage thread's wait when the queue reaches a marker or the device is removed. It is
/// dropped with its device: the fence is one more reference to it, and Direct3D 12 opens no new
/// device on an adapter while a removed one is still held. The fence goes before the event it
/// raises.
pub(crate) struct Watch {
    fence: ID3D12Fence,
    queue: ID3D12CommandQueue,
    wake: Signal,
    marked: u64,
}

impl Watch {
    /// A watch on `device`, its wake armed for the removal. None when the device isn't Direct3D
    /// 12's, is already removed, or the system gives no fence or event.
    pub(crate) fn new(device: &wgpu::Device) -> Option<Self> {
        // SAFETY: the hal device is only read for its raw device and queue; wgpu keeps owning both.
        let hal = unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }?;
        // SAFETY: a live device makes a fence that starts at zero, owned by the value made.
        let made = unsafe { hal.raw_device().CreateFence(0, D3D12_FENCE_FLAG_NONE) };
        let fence: ID3D12Fence = made.ok()?;
        let queue = hal.raw_queue().clone();
        drop(hal);
        let wake = Signal::new()?;
        // SAFETY: the fence and the event live until the value drops, the fence first. Direct3D
        // 12 completes every fence at this value when the device is removed, and only then.
        unsafe { fence.SetEventOnCompletion(u64::MAX, wake.handle()) }.ok()?;
        Some(Self {
            fence,
            queue,
            wake,
            marked: 0,
        })
    }

    /// Queues the next marker behind everything the queue was handed and arms the wake for it.
    /// Whether both took: a marker that isn't queued and armed is not counted.
    pub(crate) fn mark(&mut self) -> bool {
        let next = self.marked + 1;
        // SAFETY: a live queue and fence; the queue sets the fence to `next` once it has run
        // everything handed to it before this call.
        if unsafe { self.queue.Signal(&self.fence, next) }.is_err() {
            return false;
        }
        self.marked = next;
        // SAFETY: the fence and the event live until the value drops, the fence first.
        unsafe { self.fence.SetEventOnCompletion(next, self.wake.handle()) }.is_ok()
    }

    /// Whether the queue has reached the newest marker, or none once the device is removed. It
    /// is one read: a removed device's fence reads as `u64::MAX`, which no marker is, so
    /// `Some(true)` is only ever read from a device that was still there.
    pub(crate) fn reached(&self) -> Option<bool> {
        // SAFETY: takes no arguments and reads the fence's value.
        let completed = unsafe { self.fence.GetCompletedValue() };
        (completed != u64::MAX).then_some(completed >= self.marked)
    }

    /// The event the markers and the removal raise, for the wait.
    pub(super) fn wake(&self) -> &Signal {
        &self.wake
    }
}

/// A hold on a device's queue that only [`Gate::open`] lifts, so a test decides when the queue
/// reaches a marker.
#[cfg(test)]
pub(crate) struct Gate(ID3D12Fence);

#[cfg(test)]
impl Watch {
    /// Makes the queue wait, ahead of everything it is handed from now on, for the gate.
    pub(crate) fn hold(&self, device: &wgpu::Device) -> Gate {
        // SAFETY: the hal device is only read for its raw device; wgpu keeps owning it.
        let hal = unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }.expect("a Direct3D 12 device");
        // SAFETY: a live device makes a fence that starts at zero, owned by the value made.
        let made = unsafe { hal.raw_device().CreateFence(0, D3D12_FENCE_FLAG_NONE) };
        let gate: ID3D12Fence = made.expect("a fence");
        drop(hal);
        // SAFETY: a live queue and fence; the queue runs nothing handed to it after this call
        // until the fence reads one.
        unsafe { self.queue.Wait(&gate, 1) }.expect("the queue takes the wait");
        Gate(gate)
    }
}

#[cfg(test)]
impl Gate {
    /// Lets the queue go on. The device must still be there.
    pub(crate) fn open(&self) {
        // SAFETY: sets this fence's own value, which only the queue's wait reads.
        unsafe { self.0.Signal(1) }.expect("the gate opens");
    }
}
