//! The label sheet without a raster: cells in rows inside the page, the list's reservation, the
//! mesh's primitive numbers across parts, nothing kept past a cancel or into the next geometry,
//! and no place or colour in debug output.

use kumochi_scene::{GlobalBudget, display::Prim};

use super::{cache, empty_rect, fixture, label};
use crate::{
    BuildInput, Color, Cursor, Failure, GeometryId, Label, Mesh, Shape, Sheet,
    limits::{BATCH_TEXT_BYTES, MAX_LABELS},
    stage::colour_glyphs,
};

fn ink() -> Label {
    Label {
        baseline: 0,
        anchor: [0.0; 2],
        color: Color {
            rgb: 0x33_66_99,
            opacity: 1.0,
        },
        recolour: true,
    }
}

fn place(sheet: &mut Sheet, size: [u16; 2]) -> Result<[u16; 2], Failure> {
    sheet.place(0, size, ink())
}

#[test]
fn cells_pack_left_to_right_in_rows_and_the_page_refuses_what_it_cant_hold() {
    let mut sheet = Sheet::new();
    sheet.begin(GeometryId(1));
    assert_eq!(place(&mut sheet, [1000, 10]), Ok([0, 0]));
    assert_eq!(
        place(&mut sheet, [1048, 20]),
        Ok([1000, 0]),
        "a cell fills its row to the page's edge"
    );
    assert_eq!(
        place(&mut sheet, [1, 5]),
        Ok([0, 20]),
        "the next row starts below the row's tallest cell"
    );
    assert_eq!(
        place(&mut sheet, [2049, 1]),
        Err(Failure::Label),
        "wider than the page"
    );
    assert_eq!(
        place(&mut sheet, [20_002, 1]),
        Err(Failure::Label),
        "a label at the largest size"
    );
    assert_eq!(
        place(&mut sheet, [1, 321]),
        Err(Failure::Label),
        "taller than the page"
    );
    assert_eq!(
        place(&mut sheet, [1, 1]),
        Ok([1, 20]),
        "a refusal moved nothing"
    );
    assert_eq!(
        place(&mut sheet, [2048, 295]),
        Ok([0, 25]),
        "a page-wide cell in the last row"
    );
    assert_eq!(
        place(&mut sheet, [1, 1]),
        Err(Failure::Label),
        "one row past the bottom"
    );
    let cells: Vec<[u16; 4]> = sheet.placed().iter().map(|placed| placed.cell).collect();
    assert_eq!(
        cells,
        [
            [0, 0, 1000, 10],
            [1000, 0, 1048, 20],
            [0, 20, 1, 5],
            [1, 20, 1, 1],
            [0, 25, 2048, 295]
        ]
    );
}

#[test]
fn a_sheet_takes_max_labels_and_fails_one_more_with_room_left_on_the_page() {
    let mut sheet = Sheet::new();
    sheet.begin(GeometryId(1));
    for n in 0..MAX_LABELS {
        assert!(place(&mut sheet, [1, 1]).is_ok(), "label {n} fits");
    }
    assert_eq!(
        place(&mut sheet, [1, 1]),
        Err(Failure::Label),
        "the page has room and the list doesn't"
    );
    assert_eq!(sheet.placed().len(), MAX_LABELS);
    assert_eq!(
        sheet.placed().last().map(|placed| placed.cell),
        Some([2047, 1, 1, 1])
    );
    assert_eq!(sheet.reserved(), Sheet::BYTES, "the list never grew");
}

#[test]
fn labels_carry_the_mesh_primitive_number_across_a_continued_part() {
    let mut prims = vec![empty_rect()];
    prims.extend(vec![label(&"🙂".repeat(400)); BATCH_TEXT_BYTES / 1600]);
    prims.push(label(&"🙂".repeat(BATCH_TEXT_BYTES % 1600 / 4)));
    prims.extend([empty_rect(), label("a")]);
    let two = cache(3, 2, &prims);
    let (mut input, mut mesh, mut sheet) = (BuildInput::new(), Mesh::new(), Sheet::new());
    mesh.begin(two.id());
    sheet.begin(two.id());
    let (mut from, mut froms, mut numbers) = (Cursor::START, Vec::new(), Vec::new());
    for _ in 0..2 {
        input.wipe();
        let to = input.add(&two, from).expect("each batch copies");
        mesh.extend(&input).expect("the mesh takes each part");
        let part = input.part(two.id()).expect("the batch holds a part");
        froms.push(part.from);
        let first = sheet.placed().len();
        sheet
            .extend(&input, part, |sheet: &mut Sheet, prim: u32, _: Shape| {
                sheet.place(prim, [1, 1], ink()).map(drop)
            })
            .expect("every label fits");
        let prims = sheet.placed()[first..].iter().take(3);
        numbers.push(prims.map(|placed| placed.prim).collect::<Vec<_>>());
        from = to.expect("a later batch holds the rest");
    }
    input.wipe();
    assert_eq!(
        froms,
        [
            Cursor::START,
            Cursor {
                object: 0,
                prim: 166
            }
        ],
        "the second part continues an object"
    );
    assert_eq!(
        numbers,
        [vec![1, 2, 3], vec![166, 168, 169]],
        "a rect takes a number too"
    );
}

#[test]
fn a_cancelled_build_keeps_no_labels_and_a_restart_fails_the_same_way() {
    let labels = cache(4, 1, &[label("a"), label("b")]);
    let mut input = BuildInput::new();
    assert_eq!(input.add(&labels, Cursor::START), Ok(None));
    let part = input.part(labels.id()).expect("its part");
    let wide = |sheet: &mut Sheet, prim: u32, _: Shape| {
        let size = if prim == 0 { [1, 1] } else { [2049, 1] };
        sheet.place(prim, size, ink()).map(drop)
    };
    let mut sheet = Sheet::new();
    for start in ["first", "restart"] {
        sheet.begin(labels.id());
        assert_eq!(
            sheet.extend(&input, part, wide),
            Err(Failure::Label),
            "{start}"
        );
        assert_eq!(
            sheet.placed().len(),
            1,
            "the {start}'s first label was placed"
        );
        sheet.cancel();
        assert!(
            sheet.placed().is_empty(),
            "the cancelled {start} keeps none"
        );
        sheet.finish();
        assert_eq!(
            sheet.geometry(),
            None,
            "nothing finishes after the {start}'s cancel"
        );
    }
    sheet.begin(labels.id());
    sheet
        .extend(&input, part, |sheet: &mut Sheet, prim: u32, _: Shape| {
            sheet.place(prim, [1, 1], ink()).map(drop)
        })
        .expect("both fit");
    sheet.finish();
    sheet.cancel();
    input.wipe();
    assert_eq!(
        sheet.geometry(),
        Some(labels.id()),
        "a finished build stays"
    );
    assert_eq!(sheet.placed().len(), 2);
}

#[test]
fn a_sheet_and_its_labels_show_no_place_or_colour_in_debug() {
    let mut sheet = Sheet::new();
    sheet.begin(GeometryId(1));
    let label = Label {
        baseline: 37,
        anchor: [987.5, 654.25],
        color: Color {
            rgb: 0xAB_CD_EF,
            opacity: 0.5,
        },
        recolour: false,
    };
    sheet.place(4321, [1234, 56], label).expect("it fits");
    let shown = format!("{sheet:?} {:?} {label:?}", sheet.placed());
    for planted in [
        "4321", "1234", "56", "37", "987", "654", "abcdef", "ABCDEF", "11259375", "0.5",
    ] {
        assert!(!shown.contains(planted), "{planted} is in {shown}");
    }
}

#[test]
fn a_second_geometry_starts_on_an_empty_sheet_after_a_finished_one() {
    let first = cache(5, 1, &[empty_rect(), label("a"), label("b")]);
    let second = cache(6, 1, &[label("c")]);
    let (mut input, mut sheet) = (BuildInput::new(), Sheet::new());
    for labels in [&first, &second] {
        input.wipe();
        assert_eq!(input.add(labels, Cursor::START), Ok(None));
        let part = input.part(labels.id()).expect("its part");
        sheet.begin(labels.id());
        assert_eq!(
            sheet.geometry(),
            None,
            "nothing is finished while it builds"
        );
        sheet
            .extend(&input, part, |sheet: &mut Sheet, prim: u32, _: Shape| {
                sheet.place(prim, [100, 10], ink()).map(drop)
            })
            .expect("every label fits");
        sheet.finish();
    }
    input.wipe();
    assert_eq!(sheet.geometry(), Some(second.id()));
    let placed: Vec<(u32, [u16; 4])> = sheet
        .placed()
        .iter()
        .map(|placed| (placed.prim, placed.cell))
        .collect();
    assert_eq!(
        placed,
        [(0, [0, 0, 100, 10])],
        "only the second geometry's label, numbered and placed from the start"
    );
}

#[test]
fn colour_glyphs_are_the_emoji_presentation_ranges_and_the_selector() {
    let flagged = [
        0x231A, 0x231B, 0x23E9, 0x23EC, 0x23F0, 0x23F3, 0x25FD, 0x25FE, 0x2600, 0x27BF, 0x2B1B,
        0x2B1C, 0x2B50, 0x2B55, 0xFE0F, 0x1_F000, 0x1_FAFF,
    ];
    let plain = [
        0x2319, 0x231C, 0x23E8, 0x23ED, 0x23EF, 0x23F1, 0x23F2, 0x23F4, 0x25FC, 0x25FF, 0x27C0,
        0x2B1A, 0x2B1D, 0x2B4F, 0x2B51, 0x2B54, 0x2B56, 0xFE0E, 0x1_EFFF, 0x1_FB00,
    ];
    let text = |scalar: u32| format!("a{}b", char::from_u32(scalar).expect("a scalar"));
    for scalar in flagged {
        assert!(
            colour_glyphs(&text(scalar)),
            "U+{scalar:X} is drawn in colour"
        );
    }
    for scalar in plain {
        assert!(!colour_glyphs(&text(scalar)), "U+{scalar:X} is not");
    }
}

/// Whether no geometry follows text in `prims`, which drawing each record's labels after its
/// geometry needs.
fn text_last(prims: &[Prim]) -> bool {
    let text = |prim: &Prim| matches!(prim, Prim::Text { .. });
    prims.iter().skip_while(|prim| !text(prim)).all(text)
}

/// The body of each step record in a recorded response, found by matching its braces outside
/// strings.
pub(super) fn steps(response: &str) -> Vec<String> {
    let mut steps = Vec::new();
    let mut rest = response;
    while let Some(at) = rest.find(r#"{"step":"#) {
        let body = &rest[at + r#"{"step":"#.len()..];
        let (mut depth, mut quoted, mut escaped) = (0, false, false);
        let end = body
            .char_indices()
            .find_map(|(at, character)| {
                match (quoted, escaped, character) {
                    (true, true, _) => escaped = false,
                    (true, false, '\\') => escaped = true,
                    (true, false, '"') => quoted = false,
                    (false, _, '"') => quoted = true,
                    (false, _, '{') => depth += 1,
                    (false, _, '}') => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(at + 1);
                        }
                    }
                    _ => {}
                }
                None
            })
            .expect("a closed step");
        steps.push(body[..end].to_owned());
        rest = &body[end..];
    }
    steps
}

#[test]
fn every_paint_item_of_the_recorded_drawings_ends_with_its_text() {
    assert!(
        !text_last(&[label("a"), empty_rect()]),
        "the check sees geometry after text"
    );
    let drawings = [
        include_str!("../../../brain/fixtures/responses/draw_water_cycle.json"),
        include_str!("../../../brain/fixtures/responses/draw_y_squared_1.json"),
        include_str!("../../../brain/fixtures/responses/draw_y_squared_2.json"),
        include_str!("../../../scene/tests/fixtures/canvas-graph.json"),
    ];
    let mut budget = GlobalBudget::default();
    for (n, drawing) in drawings.iter().enumerate() {
        let steps = steps(drawing);
        let frame = fixture::sample(&fixture::view(&format!("d{n}"), &steps, &mut budget));
        let items: Vec<_> = frame.paint_items().collect();
        assert!(
            items
                .iter()
                .any(|(_, _, prims)| prims.iter().any(|prim| matches!(prim, Prim::Text { .. }))),
            "drawing {n} has text"
        );
        for (item, first, prims) in items {
            assert!(
                text_last(prims),
                "drawing {n}: geometry after text in {:?} from {first}",
                item.handle
            );
        }
    }
}
