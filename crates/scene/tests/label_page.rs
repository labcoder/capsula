//! A picture's labels admitted against the shell's label page, packed as its renderer packs them.
use kumochi_scene::{
    Admission, GlobalBudget, Record, SceneState,
    display::{MeasureError, Prim, TextMeasure, TextStyle},
    layout::{LayoutState, PrepareError, PrepareInput, SurfaceGeometry, prepare},
    parse_record,
    theme::Theme,
};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::AtomicBool};

/// Measures a label written `<width>x<height>` at that size, narrowed to its wrap width and
/// twice as tall in bold, an empty one as one line's height with no width, and any other, such as
/// a chart's tick, at eight pixels a character and one line high.
struct Sized;
impl TextMeasure for Sized {
    fn measure(
        &mut self,
        text: &str,
        style: TextStyle,
        max_width: Option<f32>,
    ) -> Result<[f32; 2], MeasureError> {
        if text.is_empty() {
            return Ok([0.0, 10.0]);
        }
        let Some((width, height)) = text.split_once('x') else {
            let chars = u16::try_from(text.chars().count()).map_err(|_| MeasureError)?;
            return Ok([f32::from(chars) * 8.0, 10.0]);
        };
        let [width, height]: [f32; 2] = [
            width.parse().map_err(|_| MeasureError)?,
            height.parse().map_err(|_| MeasureError)?,
        ];
        Ok([
            max_width.map_or(width, |wrap| width.min(wrap)),
            if style.bold { 2.0 * height } else { height },
        ])
    }
}

/// Refuses every label, so an answer other than `TextMeasure` measured none.
struct Refusing;
impl TextMeasure for Refusing {
    fn measure(&mut self, _: &str, _: TextStyle, _: Option<f32>) -> Result<[f32; 2], MeasureError> {
        Err(MeasureError)
    }
}

fn labels(texts: &[&str]) -> Value {
    texts
        .iter()
        .enumerate()
        .map(|(n, text)| json!({"text":{"id":format!("t{n}"),"at":[0,0],"text":text}}))
        .collect()
}

/// The layout after a scene draws one step per put list.
fn layout(steps: &[Value]) -> LayoutState {
    walk(steps).0
}

/// Whether each step cuts a label it draws, one step per put list or step body.
fn cuts(steps: &[Value]) -> Vec<bool> {
    walk(steps).1
}

fn walk(steps: &[Value]) -> (LayoutState, Vec<bool>) {
    let Ok(Record::Begin(header)) =
        parse_record(br#"{"begin":{"v":1,"scene":"page","surface":"inline","alt":""}}"#)
    else {
        panic!("a header");
    };
    let mut scene = SceneState::begin(header).expect("scene");
    let mut budget = GlobalBudget::default();
    let mut layout = LayoutState::new(&scene);
    let mut cut = Vec::new();
    for (n, put) in steps.iter().enumerate() {
        let mut body = if put.is_array() {
            json!({"put":put})
        } else {
            put.clone()
        };
        body["id"] = json!(format!("s{n}"));
        let source = json!({ "step": body }).to_string();
        let Record::Step(step) = parse_record(source.as_bytes()).expect("a step") else {
            panic!("a step");
        };
        let Admission::New(candidate) = scene.admit(&step, &budget).expect("admitted") else {
            panic!("a new step");
        };
        let committed = scene.commit(candidate, &mut budget).expect("committed");
        let input = PrepareInput::new(
            committed.preparation,
            layout,
            SurfaceGeometry::default(),
            Arc::new(Theme::default()),
        )
        .map_err(|(error, _)| error)
        .expect("an input");
        let prepared =
            prepare(input.reporting_cuts(), &mut Sized, &AtomicBool::new(false)).expect("prepared");
        cut.push(prepared.labels_cut);
        layout = prepared.after;
    }
    (layout, cut)
}

/// The admission's answer, its error as its fixed code.
fn fit(layout: &LayoutState) -> Result<(), String> {
    layout
        .fit_label_page(&mut Sized, &AtomicBool::new(false))
        .map_err(|error| error.to_string())
}

fn refused() -> Result<(), String> {
    Err(PrepareError::OverLabelPage.to_string())
}

/// Four cells of 1,024 by 160 pixels, a pixel of margin on every side included, fill the page.
const FULL: [&str; 4] = ["1022x158"; 4];

#[test]
fn a_label_past_the_label_height_cuts_the_step_that_draws_it() {
    assert_eq!(cuts(&[labels(&["10x318"])]), [false]);
    assert_eq!(cuts(&[labels(&["10x319"])]), [true]);
}

#[test]
fn a_cut_label_cuts_no_later_step_and_changing_a_label_cuts_by_its_new_size() {
    let steps = [
        labels(&["10x400"]),
        json!([{"text":{"id":"other","at":[0,0],"text":"10x10"}}]),
        json!({"set":[{"target":"t0","text":"10x10"}]}),
        json!({"set":[{"target":"t0","text":"10x400"}]}),
    ];
    assert_eq!(cuts(&steps), [true, false, false, true]);
}

#[test]
fn a_repeated_cut_label_cuts_the_step_that_adds_a_copy() {
    let series = |id: &str| json!({"series":{"id":id,"in":"c","name":"10x400","data":[1,2]}});
    let steps = [
        json!([{"chart":{"id":"c","kind":"line"}}, series("a"), series("b")]),
        json!([series("third")]),
    ];
    assert_eq!(
        cuts(&steps),
        [true, true],
        "the legend draws a third copy of the name"
    );
}

#[test]
fn a_label_measured_but_never_drawn_cuts_nothing() {
    let chart =
        json!([{"chart":{"id":"c","kind":"line","box":[0,0,300,200],"x":{"label":"10x400"}}}]);
    let layout = layout(std::slice::from_ref(&chart));
    let drawn = layout
        .items()
        .iter()
        .flat_map(|item| item.primitives.iter())
        .any(|prim| matches!(prim, Prim::Text { text, .. } if text.as_str() == "10x400"));
    assert_eq!((drawn, cuts(&[chart])), (false, vec![false]));
}

#[test]
fn labels_filling_the_page_exactly_fit_and_one_more_is_refused() {
    assert_eq!(fit(&layout(&[labels(&FULL)])), Ok(()));
    let over = [
        labels(&FULL),
        json!([{"text":{"id":"more","at":[0,0],"text":"1x1"}}]),
    ];
    assert_eq!(fit(&layout(&over)), refused());
}

#[test]
fn a_picture_without_labels_fits_and_an_empty_label_still_takes_a_cell() {
    let rect = json!([{"shape":{"id":"r","kind":"rect","box":[0,0,40,40]}}]);
    assert_eq!(fit(&layout(&[rect])), Ok(()));
    assert_eq!(fit(&layout(&[labels(&[""; 40])])), Ok(()));
    let over = [
        labels(&FULL),
        json!([{"text":{"id":"more","at":[0,0],"text":""}}]),
    ];
    assert_eq!(fit(&layout(&over)), refused());
}

#[test]
fn labels_pack_in_the_renderer_s_order_by_handle_not_by_id() {
    let put = json!([
        {"text":{"id":"m","at":[0,0],"text":"1022x158"}},
        {"text":{"id":"z","at":[0,0],"text":"1022x158"}},
        {"text":{"id":"n","at":[0,0],"text":"2046x158"}},
    ]);
    assert_eq!(
        fit(&layout(&[put])),
        Ok(()),
        "m and z share a row; by id, n would split them"
    );
}

#[test]
fn many_tiny_labels_share_rows() {
    let tiny = ["2x8"; 300];
    assert_eq!(
        fit(&layout(&[labels(&tiny)])),
        Ok(()),
        "300 cells of 5 by 10"
    );
}

#[test]
fn labels_are_measured_with_their_own_wrap_and_weight() {
    let styled = |size: &str, extra: Value| {
        (0..4)
            .map(|n| {
                let mut text = json!({"id":format!("t{n}"),"at":[0,0],"text":size});
                text.as_object_mut()
                    .expect("an object")
                    .extend(extra.as_object().expect("fields").clone());
                json!({ "text": text })
            })
            .collect::<Value>()
    };
    let more = json!([{"text":{"id":"more","at":[0,0],"text":"1x1"}}]);
    let wrapped = [styled("1022x158", json!({"max_width":500})), more.clone()];
    assert_eq!(
        fit(&layout(&wrapped)),
        Ok(()),
        "four 502-pixel cells share one row"
    );
    let bold = [styled("1022x79", json!({"bold":true})), more];
    assert_eq!(
        fit(&layout(&bold)),
        refused(),
        "four 160-pixel rows fill the page"
    );
}

#[test]
fn a_cancelled_admission_stops_before_measuring() {
    let cancelled = |layout: &LayoutState| {
        layout
            .fit_label_page(&mut Refusing, &AtomicBool::new(true))
            .map_err(|error| error.to_string())
    };
    let rect = json!([{"shape":{"id":"r","kind":"rect","box":[0,0,40,40]}}]);
    let expected = Err(PrepareError::Cancelled.to_string());
    assert_eq!(cancelled(&layout(&[labels(&["1x1"])])), expected);
    assert_eq!(
        cancelled(&layout(&[rect])),
        expected,
        "with no label to measure"
    );
}
