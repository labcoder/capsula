//! A Direct3D 12 device removed under an open queue write is reported as lost, not a panic. These
//! run in their own test binary: Direct3D 12 keeps one device per adapter per process, so a
//! removal would take every other device test in the process with it.
#![cfg(windows)]

#[path = "device_removal/platform.rs"]
#[expect(unsafe_code, reason = "removes the Direct3D 12 device under wgpu")]
mod platform;

use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError,
    atomic::{AtomicBool, Ordering},
};

/// The cases remove the process's one device, so they take turns, each on a device of its own.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

const SIZE: wgpu::BufferSize = wgpu::BufferSize::new(256).expect("a non-zero size");

/// A software-adapter device with a loss flag, a buffer to write and one submission made, so the
/// next queue write begins a new pending-writes encoder.
struct Opened {
    device: wgpu::Device,
    queue: wgpu::Queue,
    buffer: wgpu::Buffer,
    lost: Arc<AtomicBool>,
    _turn: MutexGuard<'static, ()>,
}

impl Opened {
    fn new() -> Self {
        let turn = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::DX12,
            flags: wgpu::InstanceFlags::empty(),
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let options = wgpu::RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        };
        let adapter = ready(instance.request_adapter(&options)).expect("the software adapter");
        let (device, queue) =
            ready(adapter.request_device(&wgpu::DeviceDescriptor::default())).expect("a device");
        let lost = Arc::new(AtomicBool::new(false));
        let latch = Arc::clone(&lost);
        device.set_device_lost_callback(move |_, _| latch.store(true, Ordering::Release));
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: SIZE.get(),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::UNIFORM,
            mapped_at_creation: false,
        });
        queue.submit([]);
        Self {
            device,
            queue,
            buffer,
            lost,
            _turn: turn,
        }
    }

    fn lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }
}

/// wgpu's native futures are ready when made.
fn ready<T>(future: impl Future<Output = T>) -> T {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match std::pin::pin!(future).poll(&mut context) {
        std::task::Poll::Ready(answer) => answer,
        std::task::Poll::Pending => panic!("a native wgpu future is ready when made"),
    }
}

#[test]
fn a_removal_under_an_open_write_reports_the_loss_when_the_write_ends() {
    let opened = Opened::new();
    let view = opened
        .queue
        .write_buffer_with(&opened.buffer, 0, SIZE)
        .expect("a view before the removal");
    platform::remove(&opened.device);
    assert!(
        !opened.lost(),
        "nothing reports the loss while the write is open"
    );
    drop(view);
    assert!(opened.lost(), "ending the write reports the loss");
    assert!(
        opened
            .queue
            .write_buffer_with(&opened.buffer, 0, SIZE)
            .is_none(),
        "a write after the loss gets no view"
    );
}

#[test]
fn a_removal_before_a_write_gives_no_view_and_reports_the_loss() {
    let opened = Opened::new();
    platform::remove(&opened.device);
    assert!(!opened.lost(), "nothing reports the loss before the write");
    assert!(
        opened
            .queue
            .write_buffer_with(&opened.buffer, 0, SIZE)
            .is_none(),
        "no view on a removed device"
    );
    assert!(opened.lost(), "the refused write reports the loss");
}
