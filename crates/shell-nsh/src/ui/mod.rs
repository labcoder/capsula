//! The app's own design layer: the theme's tokens and the springs, which views name instead of
//! writing raw colours, lengths or timings.

#[cfg_attr(
    all(not(windows), test),
    expect(dead_code, reason = "only the Windows shell mounts the peek yet")
)]
pub(crate) mod card;
#[expect(
    dead_code,
    reason = "the bare peek paints settled shapes; the animated dock will read the springs"
)]
pub(crate) mod motion;
pub(crate) mod theme;
