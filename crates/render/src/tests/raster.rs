//! The label raster on Windows: cells sized by the public measure, ink inside the margin ring,
//! alignment in the wrapping width, grey coverage, the copy zeroed and the pass closed on every
//! refusal, and the thread's apartment left as it was found.

use std::thread;

use windows::Win32::System::Com::{COINIT, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED};

use kumochi_scene::{
    Text,
    display::{Paint, Prim, TextMeasure, TextStyle},
    geom::Vec2,
    record::{Align, Rgb},
};

use super::{FAMILY, cache, empty_rect};
use crate::{
    BuildInput, Cursor, Failure, Measure, Sheet,
    limits::PAGE,
    stage::{Raster, join, leave},
};

/// Where every fixture label's wrapping box, or ink, starts.
const ORIGIN: [f32; 2] = [10.0, 20.0];
/// Segoe UI's ascent at 14 px: 2,210 of 2,048 units per em, as `tests/shape.rs` has it.
const ASCENT: f32 = 2210.0 / 2048.0 * 14.0;

fn style(size: f32) -> TextStyle {
    TextStyle { size, bold: false }
}

/// A white 14 px label.
fn text(content: &str, wrap: Option<f32>, align: Align) -> Prim {
    sized(content, 14.0, wrap, align)
}

fn sized(content: &str, size: f32, wrap: Option<f32>, align: Align) -> Prim {
    Prim::Text {
        origin: Vec2::new(ORIGIN[0], ORIGIN[1]),
        text: Text::try_from(content.to_owned()).expect("fixture label"),
        style: style(size),
        color: Paint::from(Rgb::try_from(0xFF_FF_FF).expect("white")),
        max_width: wrap,
        align,
    }
}

/// A 14 px label in `rgb`.
fn painted(content: &str, rgb: u32) -> Prim {
    let mut prim = text(content, None, Align::Left);
    if let Prim::Text { color, .. } = &mut prim {
        *color = Paint::from(Rgb::try_from(rgb).expect("a colour"));
    }
    prim
}

fn raster() -> Raster {
    Raster::new(FAMILY).expect("Windows ships Segoe UI, WIC and Direct2D")
}

/// Rasters `prims`, one geometry's first part, on a fresh sheet.
fn rastered(page: &mut Raster, prims: &[Prim]) -> (Sheet, Result<(), Failure>) {
    let labels = cache(1, 1, prims);
    let mut input = BuildInput::new();
    input.add(&labels, Cursor::START).expect("the part copies");
    let part = input.part(labels.id()).expect("its part");
    let mut sheet = Sheet::new();
    sheet.begin(labels.id());
    let drawn = page.extend(&mut sheet, &input, part);
    input.wipe();
    (sheet, drawn)
}

/// The page's pixels in `cell`, row by row, each as B, G, R, A.
fn pixels(page: &[u8], [x, y, width, height]: [u16; 4]) -> Vec<Vec<[u8; 4]>> {
    let at = |row: u16, column: u16| {
        let start = (usize::from(row) * usize::from(PAGE[0]) + usize::from(column)) * 4;
        [0, 1, 2, 3].map(|byte| page[start + byte])
    };
    (y..y + height)
        .map(|row| (x..x + width).map(|column| at(row, column)).collect())
        .collect()
}

/// Whether nothing is drawn on the cell's outermost rows and columns.
fn ring_empty(cell: &[Vec<[u8; 4]>]) -> bool {
    let last = cell[0].len() - 1;
    let edges = cell[0].iter().chain(cell.last().expect("a row"));
    let sides = cell.iter().flat_map(|row| [&row[0], &row[last]]);
    edges.chain(sides).all(|pixel| *pixel == [0; 4])
}

/// The cell's columns that hold ink.
fn lit_columns(cell: &[Vec<[u8; 4]>]) -> Vec<usize> {
    (0..cell[0].len())
        .filter(|&column| cell.iter().any(|row| row[column][3] > 0))
        .collect()
}

fn only(sheet: &Sheet) -> [u16; 4] {
    let [placed] = sheet.placed() else {
        panic!("one label placed");
    };
    placed.cell
}

#[test]
fn a_fresh_raster_s_page_is_clear() {
    let page = raster().read().expect("the page");
    assert!(page.iter().all(|byte| *byte == 0));
}

#[test]
fn a_cell_is_the_public_measure_and_a_one_pixel_margin() {
    let content = "a\tb c\rd ef";
    let [width, height] = Measure::new(FAMILY)
        .expect("Windows ships Segoe UI")
        .measure(content, style(14.0), Some(30.0))
        .expect("it measures");
    let mut page = raster();
    let (sheet, drawn) = rastered(&mut page, &[text(content, Some(30.0), Align::Left)]);
    assert_eq!(drawn, Ok(()));
    let cell = only(&sheet);
    let margined = [width, height].map(|side| side.ceil() + 2.0);
    assert!(
        (f32::from(cell[2]) - margined[0]).abs() < 1e-3
            && (f32::from(cell[3]) - margined[1]).abs() < 1e-3,
        "{cell:?} for {margined:?}"
    );
}

#[test]
fn a_two_line_label_with_an_emoji_keeps_its_ink_inside_the_margin_ring() {
    let mut page = raster();
    let (sheet, drawn) = rastered(&mut page, &[text("a\n🙂", None, Align::Left)]);
    assert_eq!(drawn, Ok(()));
    let pixels = pixels(&page.read().expect("the page"), only(&sheet));
    assert!(ring_empty(&pixels), "nothing on the margin ring");
    let lit = pixels.iter().flatten().filter(|pixel| pixel[3] > 0).count();
    assert!(lit > 0, "the label is drawn");
}

#[test]
fn a_label_s_lowest_ink_sits_on_its_stored_baseline() {
    let mut page = raster();
    let (sheet, drawn) = rastered(&mut page, &[text("H", None, Align::Left)]);
    assert_eq!(drawn, Ok(()));
    let pixels = pixels(&page.read().expect("the page"), only(&sheet));
    let lowest = pixels
        .iter()
        .rposition(|row| row.iter().any(|pixel| pixel[3] > 0));
    assert_eq!(
        lowest,
        Some(usize::from(sheet.placed()[0].label.baseline) - 1),
        "the row just above the baseline is the last one inked"
    );
}

#[test]
fn an_aligned_label_is_shifted_within_its_wrap_and_anchored_at_its_ascent() {
    let [width, _] = Measure::new(FAMILY)
        .expect("Windows ships Segoe UI")
        .measure("Hi", style(14.0), Some(100.0))
        .expect("it measures");
    let mut page = raster();
    let (sheet, drawn) = rastered(
        &mut page,
        &[
            text("Hi", Some(100.0), Align::Center),
            text("Hi", Some(100.0), Align::Right),
            text("Hi", None, Align::Center),
        ],
    );
    assert_eq!(drawn, Ok(()));
    let shifts = [(100.0 - width) / 2.0, 100.0 - width, 0.0];
    for (placed, shift) in sheet.placed().iter().zip(shifts) {
        let [x, y] = [0, 1].map(|at| placed.label.anchor[at] - ORIGIN[at]);
        assert!(
            (x - shift).abs() < 1e-3 && (y - ASCENT).abs() < 1e-3,
            "anchored {x}, {y} from the origin where {shift}, {ASCENT} is due"
        );
    }
}

#[test]
fn a_label_is_drawn_in_its_colour_and_an_emoji_in_its_own() {
    let mut page = raster();
    let (sheet, drawn) = rastered(
        &mut page,
        &[painted("H", 0xFF_00_00), text("🙂", None, Align::Left)],
    );
    assert_eq!(drawn, Ok(()));
    let all = page.read().expect("the page");
    let [red, emoji] = [0, 1].map(|at| pixels(&all, sheet.placed()[at].cell));
    let red: Vec<&[u8; 4]> = red.iter().flatten().filter(|pixel| pixel[3] > 0).collect();
    assert!(
        !red.is_empty()
            && red
                .iter()
                .all(|&&[blue, green, red, alpha]| blue == 0 && green == 0 && red == alpha),
        "red's coverage is in the red channel alone"
    );
    assert!(
        emoji.iter().flatten().any(|&[blue, green, red, alpha]| {
            alpha > 0 && !(blue == alpha && green == alpha && red == alpha)
        }),
        "the white-brushed emoji is drawn in its own colours"
    );
    let recolour: Vec<bool> = sheet
        .placed()
        .iter()
        .map(|placed| placed.label.recolour)
        .collect();
    assert_eq!(
        recolour,
        [true, false],
        "an override reaches the text, not the emoji"
    );
}

#[test]
fn a_centred_label_whose_second_line_is_longer_starts_its_ink_at_the_margin() {
    let mut page = raster();
    let (sheet, drawn) = rastered(
        &mut page,
        &[text("Hi\nHello there", Some(100.0), Align::Center)],
    );
    assert_eq!(drawn, Ok(()));
    let pixels = pixels(&page.read().expect("the page"), only(&sheet));
    assert!(ring_empty(&pixels), "nothing on the margin ring");
    let first = lit_columns(&pixels).first().copied();
    assert!(
        first.is_some_and(|column| (1..=3).contains(&column)),
        "the longer line's ink starts at column {first:?}"
    );
}

#[test]
fn a_white_label_is_drawn_in_grey_coverage_only() {
    let mut page = raster();
    let (sheet, drawn) = rastered(&mut page, &[text("a", None, Align::Left)]);
    assert_eq!(drawn, Ok(()));
    let pixels = pixels(&page.read().expect("the page"), only(&sheet));
    let pixels: Vec<&[u8; 4]> = pixels.iter().flatten().collect();
    assert!(
        pixels.iter().any(|pixel| pixel[3] > 0),
        "the label is drawn"
    );
    assert!(
        pixels
            .iter()
            .all(|&&[blue, green, red, alpha]| blue == alpha && green == alpha && red == alpha),
        "every channel equals the coverage"
    );
}

#[test]
fn an_empty_or_blank_label_still_takes_a_cell_one_line_tall() {
    let mut page = raster();
    let (sheet, drawn) = rastered(
        &mut page,
        &[text("", None, Align::Left), text("  ", None, Align::Left)],
    );
    assert_eq!(drawn, Ok(()));
    let cells: Vec<[u16; 2]> = sheet
        .placed()
        .iter()
        .map(|placed| [placed.cell[2], placed.cell[3]])
        .collect();
    assert_eq!(cells.len(), 2, "both take a cell");
    assert_eq!(
        cells[0],
        [2, 21],
        "an empty label is the margin and one 18.62 px line"
    );
    assert!(cells[1][0] > 2 && cells[1][1] == 21, "{cells:?}");
}

#[test]
fn a_line_past_the_largest_coordinate_fails_without_a_panic() {
    let mut page = raster();
    let (sheet, drawn) = rastered(&mut page, &[sized("x", 20_000.0, None, Align::Left)]);
    assert_eq!(drawn, Err(Failure::Label));
    assert_eq!(sheet.placed().len(), 0);
}

/// A line taller than the page is kept whole and clipped: at 300 px it is (2,210 + 514) / 2,048
/// em, 399 px, so the measure is the page's 318 rows and the cell its 320.
#[test]
fn a_line_taller_than_the_page_is_kept_and_clipped() {
    let mut measure = Measure::new(FAMILY).expect("Windows ships Segoe UI");
    assert_eq!(
        measure.measure("x", style(300.0), None).map(|size| size[1]),
        Ok(318.0)
    );
    let mut page = raster();
    let (sheet, drawn) = rastered(&mut page, &[sized("x", 300.0, None, Align::Left)]);
    assert_eq!(drawn, Ok(()));
    assert_eq!(only(&sheet)[3], 320);
}

/// A label wider than the page wraps at the page's width less a cell's margin, between words or
/// inside one: 400 characters at 14 px take two 18.62 px lines, a cell as wide as the page and
/// 40 rows tall.
#[test]
fn a_label_wider_than_the_page_wraps_at_its_width() {
    let line = (2210.0 + 514.0) / 2048.0 * 14.0;
    let mut measure = Measure::new(FAMILY).expect("Windows ships Segoe UI");
    for (content, what) in [("word ".repeat(80), "words"), ("x".repeat(400), "one word")] {
        assert_eq!(
            measure.measure(&content, style(14.0), None),
            Ok([2046.0, 2.0 * line]),
            "{what}"
        );
        let mut page = raster();
        let (sheet, drawn) = rastered(&mut page, &[text(&content, None, Align::Left)]);
        assert_eq!(drawn, Ok(()), "{what}");
        assert_eq!(only(&sheet)[2..], [PAGE[0], 40], "{what}");
    }
}

#[test]
fn every_refusal_zeroes_the_label_copy_and_closes_the_pass() {
    let mut page = raster();
    let zeroed = |page: &Raster| {
        let copy = page.scratch();
        !copy.is_empty() && copy.iter().all(|unit| *unit == 0)
    };
    let good = |page: &mut Raster| rastered(page, &[empty_rect(), text("a", None, Align::Left)]);
    let big = sized(&"x".repeat(400), 100.0, None, Align::Left);
    let (_, drawn) = rastered(
        &mut page,
        &[text("SENTINEL", None, Align::Left), big.clone(), big],
    );
    assert_eq!(
        drawn,
        Err(Failure::Label),
        "two 268-row cells, two 133 px lines each, past the page's 320 rows"
    );
    assert!(zeroed(&page), "after the place is refused");
    assert_eq!(good(&mut page).1, Ok(()), "the refused pass was closed");
    let (_, drawn) = rastered(&mut page, &[sized("SENTINEL", 0.0, None, Align::Left)]);
    assert_eq!(drawn, Err(Failure::Label), "a size with no line");
    assert!(zeroed(&page), "after the shape is refused");
    assert_eq!(good(&mut page).1, Ok(()), "the refused pass was closed");
    page.refuse_end();
    let (_, drawn) = rastered(&mut page, &[text("SENTINEL", None, Align::Left)]);
    assert_eq!(drawn, Err(Failure::Label), "a pass Direct2D won't close");
    assert!(zeroed(&page), "after the end is refused");
    let (sheet, drawn) = good(&mut page);
    assert_eq!(drawn, Ok(()), "a refused end opens no pass");
    assert_eq!(sheet.placed().len(), 1);
}

/// `HRESULT`s a join answers.
const S_OK: i32 = 0;
const S_FALSE: i32 = 1;

/// On a new thread: joins an apartment first if `before` names one, rasters a label and drops
/// the raster, then joins `before`'s apartment, or a single-threaded one, again. Answers the
/// raster's result and the second join's code.
fn apartment(before: Option<COINIT>) -> (Result<(), Failure>, i32) {
    thread::spawn(move || {
        if let Some(model) = before {
            assert_eq!(join(model), S_OK, "the thread's own first join");
        }
        let drawn = rastered(&mut raster(), &[text("a", None, Align::Left)]).1;
        let again = join(before.unwrap_or(COINIT_APARTMENTTHREADED));
        leave();
        if before.is_some() {
            leave();
        }
        (drawn, again)
    })
    .join()
    .expect("the thread ends")
}

#[test]
fn the_raster_gives_back_its_own_apartment_count_and_never_another_s() {
    assert_eq!(
        apartment(None),
        (Ok(()), S_OK),
        "on a fresh thread the raster's count went with it"
    );
    assert_eq!(
        apartment(Some(COINIT_APARTMENTTHREADED)),
        (Ok(()), S_FALSE),
        "the thread's own single-threaded count stays"
    );
    assert_eq!(
        apartment(Some(COINIT_MULTITHREADED)),
        (Ok(()), S_FALSE),
        "a multithreaded thread still rasters and keeps its count"
    );
}

/// A label past the page's height keeps the whole lines that fit, in the cell its measure sizes,
/// and ends the last of them in an ellipsis, whether it breaks inside one word or between words.
/// At 14 px a line is (2,210 + 514) / 2,048 em, 18.62 px, so 17 lines fit the page's 318 rows:
/// 316.56 px, 319 rows with the margin. The ellipsis's dots sit just above the baseline, where a
/// W's right edge is its top.
#[test]
fn a_label_past_the_page_height_keeps_its_whole_lines_and_ends_in_an_ellipsis() {
    let line = (2210.0 + 514.0) / 2048.0 * 14.0;
    let mut measure = Measure::new(FAMILY).expect("Windows ships Segoe UI");
    for (content, what) in [("W".repeat(400), "one word"), ("WWW ".repeat(100), "words")] {
        assert_eq!(
            measure.measure(&content, style(14.0), Some(200.0)),
            Ok([200.0, 17.0 * line]),
            "{what}"
        );
        let mut page = raster();
        let (sheet, drawn) = rastered(
            &mut page,
            &[sized(&content, 14.0, Some(200.0), Align::Left)],
        );
        assert_eq!(drawn, Ok(()), "{what}");
        assert_eq!(only(&sheet)[2..], [202, 319], "{what}");
        trimmed(&page, &sheet, line, what);
    }
}

/// Checks that line 16 of the label on `sheet` ends in a W and line 17 in the ellipsis.
fn trimmed(page: &Raster, sheet: &Sheet, line: f32, what: &str) {
    let cell = pixels(&page.read().expect("the page"), only(sheet));
    let row = |index: usize| f32::from(u16::try_from(index).expect("a cell row"));
    let first = f32::from(sheet.placed()[0].label.baseline);
    // How far above the line's baseline the line's rightmost ink reaches, in rows.
    let reach = |kept: f32| {
        let baseline = first + (kept - 1.0) * line;
        let band: Vec<usize> = (0..cell.len())
            .filter(|&at| row(at) > baseline - line && row(at) <= baseline)
            .collect();
        let right = (0..cell[0].len())
            .rev()
            .find(|&column| band.iter().any(|&at| cell[at][column][3] > 0))
            .expect("the line has ink");
        band.iter()
            .filter(|&&at| cell[at][right][3] > 0)
            .map(|&at| baseline - row(at))
            .fold(0.0_f32, f32::max)
    };
    assert!(reach(16.0) > 6.0, "{what}: a W's right edge is its top");
    assert!(
        reach(17.0) <= 4.0,
        "{what}: the last line ends in the ellipsis's dots"
    );
}
