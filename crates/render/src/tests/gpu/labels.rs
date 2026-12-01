//! Labels drawn from a hand-made page: each sprite a 5 by 5 cell with a pixel of margin, its ink
//! a 3 by 3 block above baseline row 4, so a label's ink spans columns `x` to `x + 2` and rows
//! `y - 3` to `y - 1` for an anchor that lands on pixel `[x, y]`. Every expected pixel is worked
//! by hand; targets are powers of two, so an anchor reaches pixel space exactly.

use kumochi_scene::display::Prim;

use super::{
    CLEAR, ORIGIN, RECORDS_BYTES, built, frame, label, paint, pixel, posed, shared, software,
    square,
};
use crate::{
    BuildInput, Built, Color, Cursor, Drawn, Gpu, GpuFailure, Label, Mesh, Page, Placed, Record,
    Sheet,
    stage::Raster,
    tests::{FAMILY, cache},
};

/// Bytes between the hand-made page's rows: wider than any extent drawn, as the raster's are.
const STRIDE: u32 = 64;
/// A geometry of text alone: one padding item of each buffer.
const TEXT_BYTES: u64 = 28 + 4 + 32;
/// One sprite's atlas, 5 by 5 at 4 bytes a pixel, and its 32-byte label.
const SPRITE_BYTES: u64 = 5 * 5 * 4 + 32;
const RED: [u8; 4] = [0xFF, 0, 0, 0xFF];
const LEFT: [u8; 4] = [0x40, 0x80, 0xC0, 0xFF];
const REST: [u8; 4] = [0x10, 0x20, 0x30, 0xFF];

/// A page of `sprites`, each `[left, rest]` in RGBA: sprite `n`'s cell starts at column `5n`, its
/// ink's left column is `left` and its other two `rest`.
fn page(sprites: &[[[u8; 4]; 2]]) -> Vec<u8> {
    let mut pixels = vec![0; 5 * 64];
    for (n, [left, rest]) in sprites.iter().enumerate() {
        for row in 1..4 {
            for column in 1..4 {
                let [red, green, blue, alpha] = if column == 1 { *left } else { *rest };
                let at = row * 64 + (5 * n + column) * 4;
                pixels[at..at + 4].copy_from_slice(&[blue, green, red, alpha]);
            }
        }
    }
    pixels
}

/// Sprite `n` as the label of primitive `prim`, at `anchor`, at full opacity and recoloured by
/// an override.
fn sprite(n: u16, prim: u32, anchor: [f32; 2]) -> Placed {
    Placed {
        prim,
        cell: [5 * n, 0, 5, 5],
        label: Label {
            baseline: 4,
            anchor,
            color: Color {
                rgb: 0,
                opacity: 1.0,
            },
            recolour: true,
        },
    }
}

/// `placed` as a label with colour glyphs, which an override doesn't recolour.
fn colour_glyphs(mut placed: Placed) -> Placed {
    placed.label.recolour = false;
    placed
}

/// Geometry `id` of `objects` objects holding `prims`, uploaded with `placed` on `pixels`.
fn labelled(
    gpu: &mut Gpu,
    mesh: &mut Mesh,
    (id, objects, prims): (u64, usize, &[Prim]),
    placed: &[Placed],
    pixels: &[u8],
) -> Built {
    built(mesh, id, objects, prims);
    let page = Page {
        placed,
        pixels,
        stride: STRIDE,
    };
    gpu.upload(mesh, Some(page)).expect("it uploads")
}

/// Every pixel of an image `width` wide that isn't clear, row by row.
fn inked(pixels: &[[u8; 4]], width: u32) -> Vec<[u32; 2]> {
    (0..u32::try_from(pixels.len()).expect("pixels") / width)
        .flat_map(|y| (0..width).map(move |x| [x, y]))
        .filter(|at| pixel(pixels, width, *at) != CLEAR)
        .collect()
}

/// The 3 by 3 block whose top left is `[x, y]`.
fn block([x, y]: [u32; 2]) -> Vec<[u32; 2]> {
    (y..y + 3)
        .flat_map(|row| (x..x + 3).map(move |column| [column, row]))
        .collect()
}

fn draw(gpu: &mut Gpu, built: &Built, records: &[Record], size: [u32; 2]) -> (Drawn, Vec<[u8; 4]>) {
    let target = gpu.target(size[0], size[1]).expect("a target");
    let buf = frame(&[(built.geometry(), records)]);
    let drawn = gpu
        .draw(&target, &buf, None, &[built], ORIGIN)
        .expect("it draws");
    let pixels = gpu.read(&target);
    gpu.release_target(target).expect("its own target");
    (drawn, pixels)
}

#[test]
fn a_label_lands_whole_from_its_anchor_rounded_with_its_texels_exact_and_nothing_else() {
    let mut gpu = shared();
    let mut mesh = Mesh::new();
    let pixels = page(&[[LEFT, REST]]);
    let placed = [sprite(0, 0, [2.3, 6.7])];
    let built = labelled(
        &mut gpu,
        &mut mesh,
        (41, 1, &[label("a")]),
        &placed,
        &pixels,
    );
    let (_, image) = draw(&mut gpu, &built, &[posed(0, 0, 1, [0.0, 0.0])], [16, 16]);
    // [2.3, 6.7] lands on [2, 7]: columns 2 to 4, rows 4 to 6.
    assert_eq!(inked(&image, 16), block([2, 4]));
    assert_eq!(pixel(&image, 16, [2, 5]), LEFT);
    assert_eq!(pixel(&image, 16, [4, 5]), REST);
    gpu.release_built(built).expect("its own geometry");
}

#[test]
fn an_anchor_halfway_between_pixels_rounds_up() {
    let mut gpu = shared();
    let mut mesh = Mesh::new();
    let pixels = page(&[[REST, REST]]);
    let placed = [sprite(0, 0, [2.5, 5.5]), sprite(0, 1, [9.5, 12.5])];
    let prims = [label("a"), label("b")];
    let built = labelled(&mut gpu, &mut mesh, (42, 1, &prims), &placed, &pixels);
    let (_, image) = draw(&mut gpu, &built, &[posed(0, 0, 2, [0.0, 0.0])], [16, 16]);
    // Half up: [3, 6] and [10, 13]. Half to even would give [2, 6] and [10, 12], half down
    // [2, 5] and [9, 12].
    let mut expected = block([3, 3]);
    expected.extend(block([10, 10]));
    assert_eq!(inked(&image, 16), expected);
    gpu.release_built(built).expect("its own geometry");
}

#[test]
fn opacity_and_an_override_scale_the_premultiplied_texel_once_and_colour_glyphs_keep_theirs() {
    let mut gpu = shared();
    let mut mesh = Mesh::new();
    let texel = [200, 100, 50, 200];
    let pixels = page(&[[texel, texel]]);
    let placed = [
        sprite(0, 0, [1.0, 4.0]),
        sprite(0, 1, [5.0, 4.0]),
        colour_glyphs(sprite(0, 2, [9.0, 4.0])),
        sprite(0, 3, [13.0, 4.0]),
    ];
    let built = labelled(
        &mut gpu,
        &mut mesh,
        (43, 4, &[label("a")]),
        &placed,
        &pixels,
    );
    let green = Some(Color {
        rgb: 0x00_FF_00,
        opacity: 0.5,
    });
    let records = [
        Record {
            opacity: 0.5,
            ..posed(0, 0, 1, [0.0, 0.0])
        },
        Record {
            color: green,
            ..posed(1, 0, 1, [0.0, 0.0])
        },
        Record {
            color: green,
            ..posed(2, 0, 1, [0.0, 0.0])
        },
        Record {
            opacity: 2.0,
            ..posed(3, 0, 1, [0.0, 0.0])
        },
    ];
    let (_, image) = draw(&mut gpu, &built, &records, [16, 8]);
    assert_eq!(
        pixel(&image, 16, [2, 2]),
        [100, 50, 25, 100],
        "half of each channel"
    );
    assert_eq!(
        pixel(&image, 16, [6, 2]),
        [0, 100, 0, 100],
        "green under half the coverage"
    );
    assert_eq!(
        pixel(&image, 16, [10, 2]),
        [100, 50, 25, 100],
        "its own colour, half faded"
    );
    assert_eq!(
        pixel(&image, 16, [14, 2]),
        texel,
        "an opacity past 1 draws it once"
    );
    gpu.release_built(built).expect("its own geometry");
}

#[test]
fn a_label_s_own_opacity_scales_it_with_the_record_s_and_the_override_s() {
    let mut gpu = shared();
    let mut mesh = Mesh::new();
    let texel = [200, 100, 50, 200];
    let pixels = page(&[[texel, texel]]);
    let mut placed = [sprite(0, 0, [1.0, 4.0]), sprite(0, 1, [5.0, 4.0])];
    for label in &mut placed {
        label.label.color.opacity = 0.5;
    }
    let built = labelled(
        &mut gpu,
        &mut mesh,
        (51, 2, &[label("a")]),
        &placed,
        &pixels,
    );
    let green = Record {
        color: Some(Color {
            rgb: 0x00_FF_00,
            opacity: 0.5,
        }),
        ..posed(1, 0, 1, [0.0, 0.0])
    };
    let (_, image) = draw(
        &mut gpu,
        &built,
        &[posed(0, 0, 1, [0.0, 0.0]), green],
        [8, 8],
    );
    // 0.5 of the texel: 100, 50, 25 and alpha 100.
    assert_eq!(pixel(&image, 8, [2, 2]), [100, 50, 25, 100]);
    // Green under coverage 200, times 0.5 × 0.5: 255 × 200 / 255 × 0.25 = 50, alpha 50.
    assert_eq!(pixel(&image, 8, [6, 2]), [0, 50, 0, 50]);
    gpu.release_built(built).expect("its own geometry");
}

#[test]
fn a_turned_or_mirrored_pose_moves_a_label_upright_and_its_area_scales_it() {
    let mut gpu = shared();
    let mut mesh = Mesh::new();
    let pixels = page(&[[LEFT, REST]]);
    let placed: Vec<Placed> = (0..3).map(|prim| sprite(0, prim, [2.0, 6.0])).collect();
    let built = labelled(
        &mut gpu,
        &mut mesh,
        (44, 3, &[label("a")]),
        &placed,
        &pixels,
    );
    let pose = |object, transform| Record {
        transform,
        ..posed(object, 0, 1, [0.0, 0.0])
    };
    // Turned a quarter, [2, 6] goes to [-6 + 12, 2 + 4]; mirrored, to [-2 + 12, 6].
    let turned = pose(0, [0.0, 1.0, -1.0, 0.0, 12.0, 4.0]);
    let mirrored = pose(1, [-1.0, 0.0, 0.0, 1.0, 12.0, 0.0]);
    let (_, image) = draw(&mut gpu, &built, &[turned, mirrored], [16, 16]);
    let mut expected = block([6, 3]);
    expected.extend(block([10, 3]));
    expected.sort_by_key(|[x, y]| (*y, *x));
    assert_eq!(inked(&image, 16), expected);
    assert_eq!(
        pixel(&image, 16, [6, 4]),
        LEFT,
        "turned, its left stays left"
    );
    assert_eq!(pixel(&image, 16, [10, 4]), LEFT, "mirrored, too");
    // Four wide and one tall is an area of 4, so twice the size: [2, 6] lands on [8, 14] and
    // the cell spans 6 to 15 each way. Texel centres sit every 2 pixels, so row 11 is inked
    // from column 7 to 14 and solid from 9 to 12.
    let wide = pose(2, [4.0, 0.0, 0.0, 1.0, 0.0, 8.0]);
    let (_, image) = draw(&mut gpu, &built, &[wide], [16, 16]);
    let alpha: Vec<u8> = (0..16).map(|x| pixel(&image, 16, [x, 11])[3]).collect();
    let solid: Vec<usize> = (0..16).filter(|x| alpha[*x] == 0xFF).collect();
    let any: Vec<usize> = (0..16).filter(|x| alpha[*x] != 0).collect();
    assert_eq!(solid, [9, 10, 11, 12]);
    assert_eq!(any, (7..15).collect::<Vec<_>>());
    gpu.release_built(built).expect("its own geometry");
}

#[test]
fn each_record_draws_its_own_labels_over_its_geometry_and_under_later_records() {
    let mut gpu = shared();
    let mut mesh = Mesh::new();
    let blue = [0, 0, 0xFF, 0xFF];
    let green = [0, 0xFF, 0, 0xFF];
    let pixels = page(&[[blue, blue], [green, green]]);
    let placed = [sprite(0, 1, [1.0, 4.0]), sprite(1, 3, [1.0, 4.0])];
    let prims = [
        square([0.0, 0.0], 4.0, paint(0xFF_00_00, 1.0), None),
        label("a"),
    ];
    let built = labelled(&mut gpu, &mut mesh, (45, 2, &prims), &placed, &pixels);
    let records = [posed(0, 0, 2, [0.0, 0.0]), posed(1, 0, 2, [2.0, 0.0])];
    let (_, image) = draw(&mut gpu, &built, &records, [8, 8]);
    let row = |y| (0..8).map(|x| pixel(&image, 8, [x, y])).collect::<Vec<_>>();
    let c = CLEAR;
    assert_eq!(row(0), [RED, RED, RED, RED, RED, RED, c, c]);
    for y in 1..4 {
        assert_eq!(
            row(y),
            [RED, blue, RED, green, green, green, c, c],
            "row {y}"
        );
    }
    assert_eq!(row(4), [c; 8]);
    gpu.release_built(built).expect("its own geometry");
}

#[test]
fn a_record_of_text_alone_draws_its_label() {
    let mut gpu = shared();
    let mut mesh = Mesh::new();
    let pixels = page(&[[REST, REST]]);
    let placed = [sprite(0, 0, [1.0, 4.0])];
    let built = labelled(
        &mut gpu,
        &mut mesh,
        (46, 1, &[label("a")]),
        &placed,
        &pixels,
    );
    let (drawn, image) = draw(&mut gpu, &built, &[posed(0, 0, 1, [0.0, 0.0])], [8, 8]);
    assert_eq!(
        drawn,
        Drawn {
            drawn: 1,
            empty: 0,
            unbuilt: 0
        }
    );
    assert_eq!(inked(&image, 8), block([1, 1]));
    gpu.release_built(built).expect("its own geometry");
}

#[test]
fn a_reused_slot_keeps_none_of_the_last_geometry_s_labels() {
    let mut gpu = shared();
    let mut mesh = Mesh::new();
    let pixels = page(&[[REST, REST]]);
    let prims = [label("a"), label("b"), label("c")];
    let old: Vec<Placed> = (0..3).map(|prim| sprite(0, prim, [1.0, 4.0])).collect();
    let first = labelled(&mut gpu, &mut mesh, (47, 1, &prims), &old, &pixels);
    gpu.release_built(first).expect("its own geometry");
    let placed = [sprite(0, 2, [9.0, 4.0])];
    let built = labelled(&mut gpu, &mut mesh, (48, 1, &prims), &placed, &pixels);
    // The first record sits lower, so a label it drew by mistake would show apart.
    let records = [posed(0, 0, 2, [0.0, 4.0]), posed(0, 2, 1, [0.0, 0.0])];
    let (_, image) = draw(&mut gpu, &built, &records, [16, 8]);
    assert_eq!(
        inked(&image, 16),
        block([9, 1]),
        "only the third primitive's label"
    );
    gpu.release_built(built).expect("its own geometry");
}

#[test]
fn an_upload_charges_its_atlas_and_labels_with_its_mesh() {
    let _one_at_a_time = shared();
    let pixels = page(&[[REST, REST]]);
    let placed = [sprite(0, 0, [1.0, 4.0])];
    let labels = Page {
        placed: &placed,
        pixels: &pixels,
        stride: STRIDE,
    };
    let mut mesh = Mesh::new();
    built(&mut mesh, 49, 1, &[label("a")]);
    let mut gpu = software(RECORDS_BYTES + TEXT_BYTES + SPRITE_BYTES - 1);
    assert_eq!(
        gpu.upload(&mesh, Some(labels)).err(),
        Some(GpuFailure::Budget)
    );
    assert_eq!(gpu.charged(), RECORDS_BYTES, "nothing charged");
    let plain = gpu.upload(&mesh, None).expect("the mesh alone fits");
    assert_eq!(gpu.charged(), RECORDS_BYTES + TEXT_BYTES);
    gpu.release_built(plain).expect("its own geometry");
    drop(gpu);
    let mut gpu = software(RECORDS_BYTES + TEXT_BYTES + SPRITE_BYTES);
    let built = gpu
        .upload(&mesh, Some(labels))
        .expect("it fits to the byte");
    assert_eq!(gpu.charged(), RECORDS_BYTES + TEXT_BYTES + SPRITE_BYTES);
    gpu.release_built(built).expect("its own geometry");
}

#[test]
fn a_page_s_debug_carries_no_pixel_or_placement() {
    let placed = [sprite(0, 0, [123.25, 4.0])];
    let pixels = [0xAB; 64];
    let labels = Page {
        placed: &placed,
        pixels: &pixels,
        stride: STRIDE,
    };
    let text = format!("{labels:?}");
    assert_eq!(text, "Page { labels: 1, bytes: 64, .. }");
}

#[test]
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the label's left column is a small positive pixel"
)]
fn a_rastered_label_draws_its_cell_unchanged_with_its_baseline_on_the_rounded_row() {
    let mut gpu = shared();
    let mut mesh = Mesh::new();
    let view = cache(50, 1, &[label("x")]);
    super::super::build(&mut BuildInput::new(), &mut mesh, &view).expect("it builds");
    let mut raster = Raster::new(FAMILY).expect("a raster");
    let mut input = BuildInput::new();
    input.add(&view, Cursor::START).expect("it copies");
    let mut sheet = Sheet::new();
    sheet.begin(view.id());
    let part = input.part(view.id()).expect("its part");
    raster.extend(&mut sheet, &input, part).expect("it rasters");
    input.wipe();
    let placed = sheet.placed()[0];
    // 14 px Segoe UI: an ascent of 15.107422 rounds to 15, and the margin makes the baseline 16.
    assert_eq!(placed.label.baseline, 16);
    let built = raster
        .page(placed.cell[1] + placed.cell[3], |pixels, stride| {
            let page = Page {
                placed: sheet.placed(),
                pixels,
                stride,
            };
            gpu.upload(&mesh, Some(page))
        })
        .expect("the page reads")
        .expect("it uploads");
    // Moved by [4, 4], the anchor's y is 19.107422: the baseline lands on row 19, the cell's top
    // on row 3.
    let (_, image) = draw(&mut gpu, &built, &[posed(0, 0, 1, [4.0, 4.0])], [64, 32]);
    let page = raster.read().expect("the page");
    let [x, y, width, height] = placed.cell.map(u32::from);
    let left = (placed.label.anchor[0] + 4.0).round() as u32 - 1;
    for row in 0..height {
        for column in 0..width {
            let at = usize::try_from(((y + row) * 2048 + x + column) * 4).expect("an index");
            let [blue, green, red, alpha] = [page[at], page[at + 1], page[at + 2], page[at + 3]];
            assert_eq!(
                pixel(&image, 64, [left + column, 3 + row]),
                [red, green, blue, alpha],
                "cell pixel [{column}, {row}]"
            );
        }
    }
    assert!(page.iter().any(|byte| *byte != 0), "the cell holds ink");
    let inked = inked(&image, 64);
    assert!(
        inked
            .iter()
            .all(|[cx, cy]| (left..left + width).contains(cx) && (3..3 + height).contains(cy))
    );
    gpu.release_built(built).expect("its own geometry");
}
