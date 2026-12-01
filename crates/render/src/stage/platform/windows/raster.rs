//! The label raster: one geometry's labels shaped and drawn into the one label page, a
//! premultiplied BGRA WIC bitmap of `limits::PAGE`, through a Direct2D target on it. It is made
//! on the stage thread's first label and lives on that thread, in a single-threaded apartment of
//! its own unless the thread already has one.

use std::str;

#[cfg(test)]
use windows::Win32::System::Com::COINIT;
use windows::Win32::{
    Graphics::{
        Direct2D::{
            Common::{D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT},
            D2D1_ANTIALIAS_MODE_ALIASED, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
            D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
            D2D1_RENDER_TARGET_USAGE_NONE, D2D1CreateFactory, ID2D1Factory, ID2D1RenderTarget,
            ID2D1SolidColorBrush,
        },
        Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        Imaging::{
            CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmap, IWICImagingFactory,
            WICBitmapCacheOnDemand, WICBitmapLockRead, WICRect,
        },
    },
    System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    },
};
use windows_numerics::Vector2;

use super::text::Shaper;
use crate::limits::{LABEL_TEXT_UNITS, PAGE};
use crate::stage::{BuildInput, Failure, Label, Part, Shape, Sheet, Weight, colour_glyphs, units};

/// One geometry's labels on the page. Fields drop in this order: the target, brush and page
/// before the apartment they were made in.
pub(crate) struct Raster {
    target: ID2D1RenderTarget,
    brush: ID2D1SolidColorBrush,
    /// What the target draws into, the pixels a label texture's upload reads in place.
    page: IWICBitmap,
    shaper: Shaper,
    /// One label's UTF-16 copy, zeroed after each label.
    text16: Vec<u16>,
    /// Whether anything may have been drawn since the page was last cleared.
    dirty: bool,
    /// A test's refusal of the next pass's end.
    #[cfg(test)]
    refuse_end: bool,
    /// A test's refusal of every later lock of the page.
    #[cfg(test)]
    refuse_lock: bool,
    /// This thread's apartment, if this raster joined it. It must stay the last field.
    _apartment: Apartment,
}

impl Raster {
    /// A raster shaping in `family`; none when the system lacks that family, WIC or Direct2D.
    pub(crate) fn new(family: &str) -> Option<Self> {
        let apartment = Apartment::join();
        let shaper = Shaper::new(family)?;
        // SAFETY: a static class id; no outer object.
        let wic: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
                .ok()?;
        // SAFETY: plain sizes and a static format id.
        let page = unsafe {
            wic.CreateBitmap(
                u32::from(PAGE[0]),
                u32::from(PAGE[1]),
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnDemand,
            )
        }
        .ok()?;
        // SAFETY: the factory type only.
        let factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }.ok()?;
        let properties = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        // SAFETY: the page outlives the call and the target holds it; the properties outlive it.
        let target =
            unsafe { factory.CreateWicBitmapRenderTarget(&page, &raw const properties) }.ok()?;
        let white = OPAQUE;
        // SAFETY: a colour that outlives the call; no brush properties.
        let brush = unsafe { target.CreateSolidColorBrush(&raw const white, None) }.ok()?;
        let mut raster = Self {
            target,
            brush,
            page,
            shaper,
            text16: Vec::with_capacity(LABEL_TEXT_UNITS),
            dirty: true,
            #[cfg(test)]
            refuse_end: false,
            #[cfg(test)]
            refuse_lock: false,
            _apartment: apartment,
        };
        // WIC doesn't document what a new bitmap holds, so the page is cleared before any label.
        raster.wipe();
        Some(raster)
    }

    /// Places and draws the labels of `part`, which the mesh has just taken, in one pass that is
    /// closed however the part ends.
    ///
    /// # Errors
    /// [`Failure::Label`] for a label that can't be shaped or placed, or a pass Direct2D refuses
    /// to close; the sheet's own failures otherwise.
    pub(crate) fn extend(
        &mut self,
        sheet: &mut Sheet,
        input: &BuildInput,
        part: Part<'_>,
    ) -> Result<(), Failure> {
        let mut drawing = false;
        let placed = sheet.extend(input, part, |sheet, prim, shape| {
            if !drawing {
                // SAFETY: takes nothing; no pass of this target is open.
                unsafe { self.target.BeginDraw() };
                (drawing, self.dirty) = (true, true);
            }
            self.label(sheet, input, prim, shape)
        });
        let ended = !drawing || self.end();
        placed.and(if ended { Ok(()) } else { Err(Failure::Label) })
    }

    /// Clears the page if anything may be on it.
    pub(crate) fn wipe(&mut self) {
        if !self.dirty {
            return;
        }
        // SAFETY: takes nothing; no pass of this target is open.
        unsafe { self.target.BeginDraw() };
        // SAFETY: none clears to transparent black.
        unsafe { self.target.Clear(None) };
        self.dirty = !self.end();
    }

    /// Closes the open pass; false when Direct2D refused it.
    fn end(&mut self) -> bool {
        #[cfg(test)]
        let refused = std::mem::take(&mut self.refuse_end);
        #[cfg(not(test))]
        let refused = false;
        // SAFETY: closes the pass this raster opened; no tags asked for.
        unsafe { self.target.EndDraw(None, None) }.is_ok() && !refused
    }

    /// Copies a text shape's label and draws it, zeroing the copy on every path.
    fn label(
        &mut self,
        sheet: &mut Sheet,
        input: &BuildInput,
        prim: u32,
        shape: Shape,
    ) -> Result<(), Failure> {
        let Shape::Text { text, .. } = shape else {
            return Ok(());
        };
        let text = input
            .text(text)
            .and_then(|bytes| str::from_utf8(bytes).ok())
            .ok_or(Failure::Build)?;
        units(text, &mut self.text16);
        let drawn = self.draw(sheet, prim, shape, text);
        self.text16.fill(0);
        drawn
    }

    /// Shapes the copied label, `text`, places its cell and draws it there, clipped to the cell.
    fn draw(
        &mut self,
        sheet: &mut Sheet,
        prim: u32,
        shape: Shape,
        text: &str,
    ) -> Result<(), Failure> {
        let Shape::Text {
            origin,
            size,
            bold,
            color,
            max_width,
            align,
            ..
        } = shape
        else {
            return Ok(());
        };
        let weight = if bold { Weight::Bold } else { Weight::Regular };
        let shaped = self
            .shaper
            .shaped(&self.text16, size, weight, max_width, align)
            .ok_or(Failure::Label)?;
        let [Some(width), Some(height), Some(baseline)] = [
            whole(shaped.size[0].ceil() + 2.0),
            whole(shaped.size[1].ceil() + 2.0),
            whole(shaped.ascent.round() + 1.0),
        ] else {
            return Err(Failure::Label);
        };
        let label = Label {
            baseline,
            anchor: [origin[0] + shaped.left, origin[1] + shaped.ascent],
            color,
            recolour: !colour_glyphs(text),
        };
        let [x, y] = sheet.place(prim, [width, height], label)?.map(f32::from);
        let [red, green, blue] = [1, 2, 3].map(|at| f32::from(color.rgb.to_be_bytes()[at]) / 255.0);
        let colour = D2D1_COLOR_F {
            r: red,
            g: green,
            b: blue,
            a: 1.0,
        };
        let clip = D2D_RECT_F {
            left: x,
            top: y,
            right: x + f32::from(width),
            bottom: y + f32::from(height),
        };
        let at = Vector2 {
            X: x + 1.0 - shaped.left,
            Y: y + f32::from(baseline) - shaped.ascent,
        };
        // SAFETY: a colour that outlives the call.
        unsafe { self.brush.SetColor(&raw const colour) };
        // SAFETY: a rectangle that outlives the call, inside this target's open pass.
        unsafe {
            self.target
                .PushAxisAlignedClip(&raw const clip, D2D1_ANTIALIAS_MODE_ALIASED);
        }
        // SAFETY: the layout and brush outlive the call, inside this target's open pass.
        unsafe {
            self.target.DrawTextLayout(
                at,
                &shaped.layout,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
        };
        // SAFETY: pops the clip just pushed.
        unsafe { self.target.PopAxisAlignedClip() };
        Ok(())
    }
}

/// Clears the page once more, so no label's pixels are freed with it.
impl Drop for Raster {
    fn drop(&mut self) {
        self.dirty = true;
        self.wipe();
    }
}

/// Opaque white, the brush's colour until a label sets its own.
const OPAQUE: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 1.0,
};

/// A count of pixels the caller has already rounded, as the sheet stores it, if it fits.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a whole value, checked to be in range first"
)]
fn whole(value: f32) -> Option<u16> {
    (0.0..=f32::from(u16::MAX))
        .contains(&value)
        .then_some(value as u16)
}

/// This thread's single-threaded apartment, joined once. It owns a count to give back when
/// `CoInitializeEx` answered `S_OK` or `S_FALSE`; a thread already in the multithreaded one
/// answers `RPC_E_CHANGED_MODE`, owns nothing and still rasters.
struct Apartment {
    joined: bool,
}

impl Apartment {
    fn join() -> Self {
        Self {
            // SAFETY: no reserved pointer; this thread's own apartment.
            joined: unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok(),
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.joined {
            // SAFETY: gives back the one count this joined.
            unsafe { CoUninitialize() };
        }
    }
}

impl Raster {
    /// Lends the page's top `rows` rows, in place, to `read`: their bytes, premultiplied BGRA,
    /// and the stride between rows. None when WIC refuses the lock.
    pub(crate) fn page<T>(&self, rows: u16, read: impl FnOnce(&[u8], u32) -> T) -> Option<T> {
        #[cfg(test)]
        if self.refuse_lock {
            return None;
        }
        self.lock(rows, read)
    }

    fn lock<T>(&self, rows: u16, read: impl FnOnce(&[u8], u32) -> T) -> Option<T> {
        let rect = WICRect {
            X: 0,
            Y: 0,
            Width: i32::from(PAGE[0]),
            Height: i32::from(rows),
        };
        let flags = u32::try_from(WICBitmapLockRead.0).ok()?;
        // SAFETY: a rectangle inside the page that outlives the call, for reading.
        let lock = unsafe { self.page.Lock(&raw const rect, flags) }.ok()?;
        // SAFETY: takes nothing.
        let stride = unsafe { lock.GetStride() }.ok()?;
        let (mut size, mut data) = (0, std::ptr::null_mut());
        // SAFETY: two writable answers.
        unsafe { lock.GetDataPointer(&raw mut size, &raw mut data) }.ok()?;
        if data.is_null() {
            return None;
        }
        // SAFETY: the lock keeps `size` bytes at `data` readable until it drops, after `read`.
        let bytes = unsafe { std::slice::from_raw_parts(data, usize::try_from(size).ok()?) };
        Some(read(bytes, stride))
    }
}

#[cfg(test)]
impl Raster {
    /// The page's pixels, row after row, four bytes each in B, G, R, A order.
    pub(crate) fn read(&self) -> Option<Vec<u8>> {
        let row = usize::from(PAGE[0]) * 4;
        self.lock(PAGE[1], |bytes, stride| {
            bytes
                .chunks(usize::try_from(stride).unwrap_or(row))
                .flat_map(|line| &line[..row])
                .copied()
                .collect()
        })
    }

    /// Makes every later lend of the page answer a refusal; `read` still reads it.
    pub(crate) fn refuse_lock(&mut self) {
        self.refuse_lock = true;
    }

    /// The label copy as the last label left it.
    pub(crate) fn scratch(&self) -> &[u16] {
        &self.text16
    }

    /// Makes the next pass's end answer a refusal, as a failed `EndDraw` does.
    pub(crate) fn refuse_end(&mut self) {
        self.refuse_end = true;
    }
}

/// Joins this thread's single-threaded apartment, or the multithreaded one, as another user of
/// the thread would; the `HRESULT`'s code.
#[cfg(test)]
pub(crate) fn join(model: COINIT) -> i32 {
    // SAFETY: no reserved pointer; this thread's own apartment.
    unsafe { CoInitializeEx(None, model) }.0
}

/// Gives back one count of this thread's apartment.
#[cfg(test)]
pub(crate) fn leave() {
    // SAFETY: called only after a join this test made.
    unsafe { CoUninitialize() };
}
