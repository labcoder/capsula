use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{DeleteObject, SelectObject};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetWindowRect, WS_DISABLED, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::{CleanupFailure, HitMask};
use crate::platform::presence::WindowError;
use crate::presence::line::machine::{MaskUpdate, ROW_SPANS, RowSpans};

#[test]
fn a_refused_bitmap_delete_does_not_log_on_the_cleanup_thread() {
    let mut mask = HitMask::new([1, 1]).expect("the test's mask");
    let dc = mask.dc;
    let bitmap = std::mem::take(&mut mask.bitmap);
    // SAFETY: puts back the DC's original bitmap before deleting ours.
    unsafe { SelectObject(dc, mask.previous) };
    // SAFETY: the test owns this now-deselected bitmap; the mask's slot is invalid.
    assert!(unsafe { DeleteObject(bitmap.into()) }.as_bool());

    let logs = crate::scratch::dir("mask-cleanup");
    let subscriber = crate::logging::file_subscriber(&logs, "mask").expect("a test log");
    let cleanup = tracing::subscriber::with_default(subscriber, || mask.release());
    assert_eq!(cleanup, [Some(CleanupFailure::DeleteMaskBitmap), None]);
    let logged: String = std::fs::read_dir(&logs)
        .expect("the test logs")
        .map(|file| std::fs::read_to_string(file.expect("a log file").path()).expect("log text"))
        .collect();
    assert!(
        logged.is_empty(),
        "cleanup logged on its UI thread: {logged}"
    );
}

/// An owned pixel: premultiplied BGRA with alpha 1.
const O: u32 = 0x0100_0000;
/// A row with no owned columns.
const NONE: RowSpans = [None; ROW_SPANS];

/// A hidden, disabled layered window that only this test touches; the mask uploads to it.
struct Layered(HWND);

impl Layered {
    fn new() -> Self {
        // SAFETY: creates a hidden, disabled layered window of the system STATIC class on this
        // thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_DISABLED,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
        }
        .expect("Windows creates a hidden layered test window");
        Self(hwnd)
    }
}

impl Drop for Layered {
    fn drop(&mut self) {
        // SAFETY: this thread created the window and destroys it once.
        let destroyed = unsafe { DestroyWindow(self.0) };
        assert!(
            std::thread::panicking() || destroyed.is_ok(),
            "Windows destroys the test window"
        );
    }
}

/// Row `y` of the mask's pixels.
fn row(mask: &HitMask, y: usize) -> Vec<u32> {
    // SAFETY: the DIB holds width x rows pixels for as long as the mask, and nothing writes them
    // during this read.
    let pixels = unsafe { std::slice::from_raw_parts(mask.pixels, mask.width * mask.rows.len()) };
    pixels[y * mask.width..(y + 1) * mask.width].to_vec()
}

/// `spans` on screen row 50, nothing on any other.
fn on_row_50(spans: RowSpans) -> impl Fn(i32) -> RowSpans {
    move |y| if y == 50 { spans } else { NONE }
}

#[test]
fn an_empty_or_negative_mask_is_refused() {
    for size in [[0, 4], [4, 0], [-1, 4], [4, -1]] {
        assert!(
            matches!(HitMask::new(size), Err(WindowError::MaskSize)),
            "{size:?} is refused"
        );
    }
    let mask = HitMask::new([1, 1]).expect("a 1x1 mask");
    assert_eq!((mask.width, mask.rows.len()), (1, 1), "one pixel");
    assert_eq!(row(&mask, 0), [0], "and it starts transparent");
}

#[test]
fn a_side_peek_owns_only_its_settled_pixels_until_the_last_holder_expires() {
    use std::time::{Duration, Instant};

    use crate::presence::geometry::Position;
    use crate::presence::geometry::peek::Visibility;
    use crate::presence::wanted::{Event, PeekEvent, Surfaces};

    let desk = [0, 0, 1440, 900];
    let shapes = Position::MiddleLeft.peek_shapes(desk, 1.0).expect("fits");
    let bounds @ [left, top, width, height] = shapes.envelope(desk, 1.0);
    let mut mask = HitMask::new([width, height]).expect("dock bitmap");
    let window = Layered::new();
    let mut surfaces = Surfaces::default();
    let now = Instant::now();
    for (event, ms, open) in [
        (Event::Tick, 0, false),
        (Event::Peek(PeekEvent::HoverEntered), 0, true),
        (Event::Peek(PeekEvent::HoverLeft), 10, true),
        (Event::Tick, 269, true),
        (Event::Tick, 270, false),
    ] {
        surfaces.step(now + Duration::from_millis(ms), event);
        let visibility = surfaces.wanted().peek.expect("the dock owns a band");
        assert_eq!(visibility == Visibility::Open, open);
        mask.update(window.0, bounds, |y| shapes.row_spans(y, visibility))
            .expect("the hidden proxy accepts the dock");
        for y in 0..height {
            let pixels = row(&mask, usize::try_from(y).expect("nonnegative"));
            for (x, pixel) in (left..left + width).zip(pixels) {
                let y = top + y;
                // Pixel centres against the four 22px corners of the card [30,404,340,92].
                let dx = (103 - 2 * x).max(2 * x - 695).max(0);
                let dy = (851 - 2 * y).max(2 * y - 947).max(0);
                let card = dx * dx + dy * dy <= 44 * 44;
                let strip = (0..if open { 30 } else { 24 }).contains(&x) && (402..498).contains(&y);
                assert_eq!(
                    pixel,
                    if strip || (open && card) { O } else { 0 },
                    "({x}, {y}) at {ms} ms"
                );
            }
        }
    }
}

#[test]
fn a_window_larger_than_the_mask_is_refused_and_its_own_size_is_not() {
    let window = Layered::new();
    let mut mask = HitMask::new([8, 4]).expect("an 8x4 mask");
    for (bounds, why) in [
        ([100, 50, 9, 4], "one column over"),
        ([100, 50, 8, 5], "one row over"),
        ([100, 50, -1, 4], "a negative width"),
    ] {
        assert!(
            matches!(
                mask.update(window.0, bounds, |_| NONE),
                Err(WindowError::MaskSize)
            ),
            "{why} is refused"
        );
    }
    assert_eq!(mask.window, [0; 4], "a refused size changes nothing");
    assert!(
        matches!(
            mask.update(window.0, [100, 50, 8, 4], |_| NONE),
            Ok(MaskUpdate::Moved)
        ),
        "the mask's own size is taken"
    );
    assert_eq!(mask.window, [100, 50, 8, 4], "and is where the proxy is");
}

#[test]
fn owned_spans_are_half_open_and_gaps_stay_transparent() {
    let window = Layered::new();
    let mut mask = HitMask::new([10, 2]).expect("a 10x2 mask");
    let spans = on_row_50([Some([102, 104]), Some([106, 108]), None, None]);
    assert!(
        matches!(
            mask.update(window.0, [100, 50, 10, 2], spans),
            Ok(MaskUpdate::Moved)
        ),
        "the first upload moves the proxy"
    );
    assert_eq!(
        row(&mask, 0),
        [0, 0, O, O, 0, 0, O, O, 0, 0],
        "[2, 4) and [6, 8) are owned; the gap and each right end are not"
    );
    assert_eq!(
        row(&mask, 1),
        [0; 10],
        "a row with no spans stays transparent"
    );
}

#[test]
fn only_a_move_or_a_changed_row_reaches_windows() {
    let window = Layered::new();
    let mut mask = HitMask::new([10, 2]).expect("a 10x2 mask");
    let first = [Some([102, 104]), None, None, None];
    let second = [Some([105, 107]), None, None, None];
    let bounds = [100, 50, 10, 2];
    assert!(
        matches!(
            mask.update(window.0, bounds, on_row_50(first)),
            Ok(MaskUpdate::Moved)
        ),
        "the first upload moves the proxy"
    );
    assert!(
        matches!(
            mask.update(window.0, bounds, on_row_50(first)),
            Ok(MaskUpdate::Unchanged)
        ),
        "the same rows in the same place aren't sent"
    );
    assert!(
        matches!(
            mask.update(window.0, bounds, on_row_50(second)),
            Ok(MaskUpdate::Shape)
        ),
        "a changed row is sent in place"
    );
    assert_eq!(
        row(&mask, 0),
        [0, 0, 0, 0, 0, O, O, 0, 0, 0],
        "the old span is cleared"
    );
    assert!(
        matches!(
            mask.update(window.0, [101, 50, 10, 2], on_row_50(second)),
            Ok(MaskUpdate::Moved)
        ),
        "a new origin moves the proxy"
    );
    let mut rect = RECT::default();
    // SAFETY: `rect` is writable and the window is this test's own.
    unsafe { GetWindowRect(window.0, &raw mut rect) }.expect("Windows reports the window's place");
    assert_eq!(
        [rect.left, rect.top, rect.right, rect.bottom],
        [101, 50, 111, 52],
        "Windows holds the new origin"
    );
    assert_eq!(
        row(&mask, 0),
        [0, 0, 0, 0, O, O, 0, 0, 0, 0],
        "and the same screen span lands one column further left"
    );
}

#[test]
fn a_refused_upload_sends_everything_again() {
    let window = Layered::new();
    let gone = Layered::new().0;
    let mut mask = HitMask::new([10, 2]).expect("a 10x2 mask");
    let bounds = [100, 50, 10, 2];
    assert!(
        matches!(
            mask.update(
                window.0,
                bounds,
                on_row_50([Some([102, 104]), None, None, None])
            ),
            Ok(MaskUpdate::Moved)
        ),
        "the first upload moves the proxy"
    );
    let second = [Some([105, 107]), None, None, None];
    assert!(
        matches!(
            mask.update(gone, bounds, on_row_50(second)),
            Err(WindowError::Os(_))
        ),
        "Windows refuses a destroyed window"
    );
    assert!(
        matches!(
            mask.update(window.0, bounds, on_row_50(second)),
            Ok(MaskUpdate::Moved)
        ),
        "after a refusal the next upload sends the position and every pixel"
    );
}
