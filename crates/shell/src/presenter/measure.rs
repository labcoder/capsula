//! Worker-local GPUI shaping; Noop tests cover arithmetic, not real font performance.

use std::sync::Arc;

use gpui_kit::{
    Font, FontId, FontWeight, PlatformTextSystem, SharedString, TextRun, TextSystem,
    WindowTextSystem, px,
};
use kumochi_scene::display::{MeasureError, TextMeasure, TextStyle};
use kumochi_scene::limits::{MAX_COORD, MAX_LABEL_WIDTH};

pub(crate) struct Measure {
    text: WindowTextSystem,
    family: SharedString,
    backend: Option<Arc<dyn PlatformTextSystem>>,
    faces: [Option<FontId>; 2],
}

impl Measure {
    #[cfg(test)]
    pub(crate) fn new(text: Arc<TextSystem>, family: SharedString) -> Self {
        Self::with_backend(text, family, None)
    }

    pub(crate) fn with_backend(
        text: Arc<TextSystem>,
        family: SharedString,
        backend: Option<Arc<dyn PlatformTextSystem>>,
    ) -> Self {
        Self {
            text: WindowTextSystem::new(text),
            family,
            backend,
            faces: [None; 2],
        }
    }
}

pub(crate) fn drawing_font(family: SharedString, weight: FontWeight) -> Font {
    Font {
        family,
        weight,
        ..Font::default()
    }
}

pub(crate) fn resolve_font(
    text: &TextSystem,
    backend: Option<&dyn PlatformTextSystem>,
    font: &Font,
) -> Result<FontId, MeasureError> {
    if let Some(backend) = backend {
        let exact = backend.font_id(font).map_err(|_| MeasureError)?;
        // GPUI's convenience resolver can keep a cached substitution for a now-available face.
        (text.resolve_font(font) == exact)
            .then_some(exact)
            .ok_or(MeasureError)
    } else {
        Ok(text.resolve_font(font))
    }
}

impl TextMeasure for Measure {
    fn measure(
        &mut self,
        text: &str,
        style: TextStyle,
        max_width: Option<f32>,
    ) -> Result<[f32; 2], MeasureError> {
        if !style.size.is_finite()
            || style.size <= 0.0
            || style.size > MAX_COORD
            || max_width
                .is_some_and(|width| !width.is_finite() || width <= 0.0 || width > MAX_COORD)
        {
            return Err(MeasureError);
        }
        let weight = if style.bold {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        };
        let font = drawing_font(self.family.clone(), weight);
        let face = &mut self.faces[usize::from(style.bold)];
        let font_id = if let Some(id) = *face {
            id
        } else {
            let id = resolve_font(&self.text, self.backend.as_deref(), &font)?;
            *face = Some(id);
            id
        };
        let size = px(style.size);
        let height = f32::from(self.text.ascent(font_id, size)).abs()
            + f32::from(self.text.descent(font_id, size)).abs();
        if !height.is_finite() || height <= 0.0 {
            return Err(MeasureError);
        }
        let runs = [TextRun {
            len: text.len(),
            font,
            ..TextRun::default()
        }];
        // The brain wraps every label at the label width, so the shell does too.
        let wrap = max_width.map_or(MAX_LABEL_WIDTH, |width| width.min(MAX_LABEL_WIDTH));
        let lines = self
            .text
            .shape_text(text.to_owned().into(), size, &runs, Some(px(wrap)), None)
            .map_err(|_| MeasureError)?;
        let mut measured = [0.0_f32, 0.0_f32];
        for line in lines {
            let size = line.size(px(height));
            measured[0] = measured[0].max(f32::from(size.width));
            measured[1] += f32::from(size.height);
        }
        if measured
            .iter()
            .all(|value| value.is_finite() && (0.0..=MAX_COORD).contains(value))
        {
            Ok(measured)
        } else {
            Err(MeasureError)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "manual quiet-Rez real-font worker measurement, no window or input"]
    fn measure_native_fonts_on_the_gpui_background_executor() {
        use std::{
            sync::mpsc,
            time::{Duration, Instant},
        };

        let app = gpui_kit::application();
        let text_system = app.text_system();
        let (sender, receiver) = mpsc::sync_channel(1);
        app.background_executor()
            .spawn(async move {
                let mut measure = Measure::new(text_system, Font::default().family);
                let text = "A wrapped line with Unicode Ω 中 🙂. ".repeat(10);
                let mut samples = Vec::new();
                let mut dimensions = Vec::new();
                let mut cold_ns = 0;
                for sample in 0..24 {
                    let text = format!("{text}{sample}");
                    let start = Instant::now();
                    let sizes = [false, true].map(|bold| {
                        measure
                            .measure(&text, TextStyle { size: 15.0, bold }, Some(360.0))
                            .expect("native worker shaping")
                    });
                    let elapsed = start.elapsed().as_nanos();
                    if sample == 0 {
                        cold_ns = elapsed;
                        dimensions.extend(sizes);
                    }
                    if sample >= 8 {
                        samples.push(elapsed);
                    }
                }
                sender
                    .send((cold_ns, dimensions, samples))
                    .expect("measurement receiver");
            })
            .detach();
        let (cold_ns, dimensions, samples) = receiver
            .recv_timeout(Duration::from_secs(30))
            .expect("bounded native worker completion");
        for size in dimensions {
            assert!(size[0] > 0.0 && size[0] <= 360.0);
            assert!(size[1] > 15.0 && size[1].is_finite());
        }
        println!(
            "native_text_worker regular_and_bold=true unique_text_per_sample=true logical_width=360 font_size=15 warmups=8 samples=16 cold_ns={cold_ns}"
        );
        for (sample, elapsed_ns) in samples.into_iter().enumerate() {
            println!("native_text_worker sample={sample} elapsed_ns={elapsed_ns}");
        }
    }

    /// The brain's wide measure bounds the shipped font: on this corpus its lines, width and height
    /// are never below the shell's, nor its width on a run of any one printable ASCII character,
    /// and the shell's lines are at most 1.5 em.
    #[cfg(windows)]
    #[test]
    fn the_brain_measure_bounds_the_shipped_font() {
        use kumochi_scene::display::WideMeasure;
        const CORPUS: &[&str] = &[
            "Validate the input",
            "WWWWWWWWWWWWWWWWWWWW",
            "aaaaaaaaaaa bb",
            "aaaaa-bbbbb-ccccc-ddddd-eeeee",
            "state-of-the-art non-English well\u{2026} don\u{2019}t \u{201C}quoted\u{201D}",
            "/api/v1/users/{id}/permissions?expand=roles&limit=20",
            "zed-industries/zed a=1&b=2 foo?b=2 (retry) [x] 100% #tag @name",
            "supercalifragilisticexpialidocious_and_then_some",
            "a\n\nb\n",
            "\u{6570}\u{636E}\u{5E93}\u{8FDE}\u{63A5}\u{6C60}\u{5DF2}\u{6EE1}\u{FF0C}\u{8BF7}\u{7A0D}\u{540E}\u{91CD}\u{8BD5}",
            "\u{3053}\u{3093}\u{306B}\u{3061}\u{306F}\u{30AB}\u{30BF}\u{30AB}\u{30CA}",
            "\u{D55C}\u{AD6D}\u{C5B4} \u{D14C}\u{C2A4}\u{D2B8}",
            "\u{41F}\u{440}\u{43E}\u{432}\u{435}\u{440}\u{43A}\u{430} \u{42E}\u{43D}\u{438}\u{43A}\u{43E}\u{434}\u{430} \u{429}\u{428}\u{416}",
            "\u{645}\u{631}\u{62D}\u{628}\u{627} \u{628}\u{627}\u{644}\u{639}\u{627}\u{644}\u{645} \u{633}\u{634}\u{635}\u{636}",
            "\u{1F680} Launch \u{2705} Done \u{26A0}\u{FE0F} Careful \u{2764}\u{FE0F}",
            "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} \u{1F1EF}\u{1F1F5} \u{1F44D}\u{1F3FD}",
            "e\u{301}t\u{e9} n\u{303}o \u{1EA0}\u{1EA1} \u{1D1}",
            "\u{2030} \u{2031} \u{2E3A} \u{2E3B} \u{FDFD} \u{2014}\u{2014} \u{2192} \u{2190}",
            "\ttabbed\tcolumns\t",
            "\u{1C4}\u{1F1} \u{478} \u{2DBC} \u{A51E} \u{17D8}",
        ];
        let app = gpui_kit::application();
        let mut shell = Measure::new(
            app.text_system(),
            gpui_kit::component::Theme::default().font_family,
        );
        let regular = TextStyle {
            size: 15.0,
            bold: false,
        };
        for (text, least, font) in [("\u{4E2D}", 0.9, "CJK"), ("\u{1F680}", 1.2, "emoji")] {
            let width = shell.measure(text, regular, None).expect("shaped")[0];
            assert!(
                width >= least * 15.0,
                "the {font} fallback font is missing: {width} px at 15"
            );
        }
        for (size, bold) in [(15.0, true), (15.0, false), (13.0, false)] {
            let style = TextStyle { size, bold };
            let line = shell.measure("", style, None).expect("an empty line")[1];
            assert!(line <= 1.5 * size, "line height {line} at {size}");
            for text in CORPUS {
                for width in [None, Some(180.0), Some(220.0), Some(40.0)] {
                    let real = shell.measure(text, style, width).expect("shaped");
                    let wide = WideMeasure.measure(text, style, width).expect("measured");
                    let lines = [real[1] / line, wide[1] / (1.5 * size)].map(f32::round);
                    assert!(
                        real[0] <= wide[0] && real[1] <= wide[1] && lines[0] <= lines[1],
                        "{text:?} at {size} bold {bold} width {width:?}: shell {real:?}, brain {wide:?}"
                    );
                }
            }
            for ch in ' '..='~' {
                let text = ch.to_string().repeat(20);
                let real = shell.measure(&text, style, None).expect("shaped")[0];
                let wide = WideMeasure.measure(&text, style, None).expect("measured")[0];
                assert!(
                    real <= wide,
                    "{ch:?} at {size} bold {bold}: shell {real}, brain {wide}"
                );
            }
        }
    }

    /// The body of each step record in a recorded response, found by matching its braces outside
    /// strings.
    #[cfg(windows)]
    fn steps(response: &str) -> Vec<String> {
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

    /// The drawings the engines are compared on: the recorded responses, the scene crate's
    /// producer fixtures and 44 labels of the longest text.
    #[cfg(windows)]
    fn corpus() -> Vec<(&'static str, Vec<String>)> {
        let mut drawings: Vec<_> = [
            (
                "water_cycle",
                include_str!("../../../brain/fixtures/responses/draw_water_cycle.json"),
            ),
            (
                "y_squared_1",
                include_str!("../../../brain/fixtures/responses/draw_y_squared_1.json"),
            ),
            (
                "y_squared_2",
                include_str!("../../../brain/fixtures/responses/draw_y_squared_2.json"),
            ),
            (
                "canvas_graph",
                include_str!("../../../scene/tests/fixtures/canvas-graph.json"),
            ),
        ]
        .into_iter()
        .map(|(name, response)| (name, steps(response)))
        .collect();
        for (name, source) in [
            (
                "mermaid_branching",
                include_str!("../../../scene/tests/fixtures/mermaid/gates/branching.mmd"),
            ),
            (
                "mermaid_labelled_edges",
                include_str!("../../../scene/tests/fixtures/mermaid/gates/labelled-edges.mmd"),
            ),
            (
                "mermaid_long_label_cycle",
                include_str!("../../../scene/tests/fixtures/mermaid/gates/long-label-cycle.mmd"),
            ),
            (
                "mermaid_nested_cross_group",
                include_str!("../../../scene/tests/fixtures/mermaid/gates/nested-cross-group.mmd"),
            ),
            (
                "mermaid_orientations",
                include_str!("../../../scene/tests/fixtures/mermaid/gates/orientations.mmd"),
            ),
            (
                "mermaid_self_loop",
                include_str!("../../../scene/tests/fixtures/mermaid/gates/self-loop.mmd"),
            ),
            (
                "mermaid_two_way",
                include_str!("../../../scene/tests/fixtures/mermaid/gates/two-way.mmd"),
            ),
        ] {
            let source = source
                .replace('\r', "")
                .replace('\\', r"\\")
                .replace('"', r#"\""#)
                .replace('\n', r"\n");
            let mermaid = format!(r#"{{"mermaid":{{"in":"target","src":"{source}"}}}}"#);
            let put = format!(r#"{{"diagram":{{"id":"target"}}}},{mermaid}"#);
            let graph = format!(r#"{{"id":"graph","put":[{put}]}}"#);
            drawings.push((name, vec![graph]));
        }
        let text = "x".repeat(kumochi_scene::limits::MAX_TEXT_CHARS);
        let labels: Vec<String> = (0..44)
            .map(|n| format!(r#"{{"text":{{"id":"t{n}","at":[0,0],"text":"{text}"}}}}"#))
            .collect();
        drawings.push((
            "at_limit",
            vec![format!(r#"{{"id":"labels","put":[{}]}}"#, labels.join(","))],
        ));
        drawings
    }

    /// A measure that keeps each distinct request layout makes of it.
    #[cfg(windows)]
    struct Kept<'a, M> {
        measure: &'a mut M,
        asked: Vec<(String, TextStyle, Option<f32>)>,
    }

    #[cfg(windows)]
    impl<M: TextMeasure> TextMeasure for Kept<'_, M> {
        fn measure(
            &mut self,
            text: &str,
            style: TextStyle,
            max_width: Option<f32>,
        ) -> Result<[f32; 2], MeasureError> {
            let ask = (text.to_owned(), style, max_width);
            if !self.asked.contains(&ask) {
                self.asked.push(ask);
            }
            self.measure.measure(text, style, max_width)
        }
    }

    /// The size of the union of every object's bounds once `steps` are laid out with
    /// `measure` in an overlay scene.
    #[cfg(windows)]
    fn laid_out(steps: &[String], measure: &mut impl TextMeasure) -> [f32; 2] {
        use std::sync::atomic::AtomicBool;

        use kumochi_scene::{
            Admission, Frame, GlobalBudget, Record, SceneState, SceneView,
            display::PaintWork,
            layout::{LayoutState, PrepareInput, SurfaceGeometry, prepare},
            motion::synthetic_duration_ms,
            parse_record,
            theme::Theme,
        };

        let begin = br#"{"begin":{"v":1,"scene":"drawing","surface":"overlay","alt":""}}"#;
        let Ok(Record::Begin(begin)) = parse_record(begin) else {
            panic!("begin fixture");
        };
        let mut budget = GlobalBudget::default();
        let mut scene = SceneState::begin(begin).expect("fixture scene");
        let mut view = SceneView::new(&LayoutState::new(&scene), 0);
        for body in steps {
            let Ok(Record::Step(step)) = parse_record(format!(r#"{{"step":{body}}}"#).as_bytes())
            else {
                panic!("step fixture");
            };
            let Admission::New(candidate) = scene.admit(&step, &budget).expect("admitted step")
            else {
                panic!("new fixture step");
            };
            let committed = scene
                .commit(candidate, &mut budget)
                .expect("committed step");
            let input = PrepareInput::new(
                committed.preparation,
                view.layout().clone(),
                SurfaceGeometry::default(),
                Arc::new(Theme::default()),
            )
            .expect("consecutive preparation")
            .with_paint_cap(Some(PaintWork::LIMITS));
            let prepared = prepare(input, measure, &AtomicBool::new(false)).expect("prepared");
            let segment = synthetic_duration_ms(prepared.step().say.as_ref());
            view.activate(prepared, 0, segment, &mut Frame::new())
                .expect("fresh activation");
        }
        let (mut low, mut high) = ([f32::MAX; 2], [f32::MIN; 2]);
        for item in view.layout().items() {
            let rect = item.bounds;
            low = [low[0].min(rect.origin.x), low[1].min(rect.origin.y)];
            high = [
                high[0].max(rect.origin.x + rect.size.x),
                high[1].max(rect.origin.y + rect.size.y),
            ];
        }
        [high[0] - low[0], high[1] - low[1]]
    }

    /// Every label of the corpus through GPUI's measure and DirectWrite's, and DirectWrite's lines
    /// against the profile sampled on it. It prints numbers only, never a label's text.
    #[cfg(windows)]
    #[test]
    #[ignore = "manual real-font text engine measurement on a quiet machine, no window or input"]
    fn measure_text_engine() {
        use std::time::{Duration, Instant};

        use kumochi_scene::display::ProfileMeasure;
        use kumochi_shell_core::presenter::text_profile;

        const DIRECTWRITE: &str = "Segoe UI";
        let start = Instant::now();
        let mut fresh = kumochi_render::Measure::new(DIRECTWRITE).expect("Windows ships Segoe UI");
        let made = start.elapsed();
        let start = Instant::now();
        let profile = text_profile::sample(&mut fresh, start + Duration::from_secs(5));
        let sampled = start.elapsed();
        println!(
            "text_engine profile measure_new_ns={} sample_ms={:.3} \
            budget_ms=250 within={} sampled={}",
            made.as_nanos(),
            sampled.as_secs_f64() * 1e3,
            sampled <= Duration::from_millis(250),
            profile.is_some()
        );
        let mut profiled = ProfileMeasure::new(profile);
        let mut direct = kumochi_render::Measure::new(DIRECTWRITE).expect("Windows ships Segoe UI");
        let app = gpui_kit::application();
        let family = gpui_kit::component::Theme::default().font_family;
        println!("text_engine fonts gpui={family} directwrite={DIRECTWRITE}");
        let mut gpui = Measure::new(app.text_system(), family);
        let (mut over_total, mut size_total, mut lines_total) = (0, 0, 0);
        for (name, steps) in corpus() {
            let mut kept = Kept {
                measure: &mut direct,
                asked: Vec::new(),
            };
            let size = [laid_out(&steps, &mut kept), laid_out(&steps, &mut gpui)];
            let asked = kept.asked;
            let (mut over, mut lines_over, mut failed, mut worst) = (0, 0, 0, [0.0_f32; 2]);
            for (text, style, width) in &asked {
                let line = |measure: &mut dyn TextMeasure| measure.measure("", *style, None);
                match (
                    direct.measure(text, *style, *width),
                    gpui.measure(text, *style, *width),
                    profiled.measure(text, *style, *width),
                    line(&mut direct),
                    line(&mut profiled),
                ) {
                    (Ok(dw), Ok(gp), Ok(pr), Ok(dw_line), Ok(pr_line)) => {
                        let gap = [(dw[0] - gp[0]).abs(), (dw[1] - gp[1]).abs()];
                        worst = [worst[0].max(gap[0]), worst[1].max(gap[1])];
                        over += usize::from(gap[0] > 1.0 || gap[1] > 1.0);
                        let lines = [dw[1] / dw_line[1], pr[1] / pr_line[1]].map(f32::round);
                        lines_over += usize::from(lines[0] > lines[1]);
                    }
                    _ => failed += 1,
                }
            }
            let pct =
                [0, 1].map(|axis| (size[0][axis] - size[1][axis]).abs() / size[1][axis] * 100.0);
            println!(
                "text_engine agreement drawing={name} measures={} failed={failed} max_dw_px={:.3} \
                max_dh_px={:.3} over_1px={over} size_dw_pct={:.3} \
                size_dh_pct={:.3} dw_lines_over_profile={lines_over}",
                asked.len(),
                worst[0],
                worst[1],
                pct[0],
                pct[1]
            );
            over_total += over;
            size_total += usize::from(pct[0] > 0.5 || pct[1] > 0.5);
            lines_total += lines_over;
        }
        println!(
            "text_engine verdict over_1px={over_total} drawings_over_half_pct={size_total} \
            dw_lines_over_profile={lines_total} stop={}",
            lines_total > 0
        );
    }

    #[gpui::test]
    fn the_conformance_font_is_the_one_drawings_measure_with(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::component::ActiveTheme as _;
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(cx);
            assert_eq!(
                cx.theme().font_family,
                gpui_kit::component::Theme::default().font_family
            );
        });
    }

    fn measure() -> Measure {
        Measure::new(
            Arc::new(TextSystem::new(Arc::new(gpui_kit::NoopTextSystem::new()))),
            Font::default().family,
        )
    }

    #[test]
    fn invalid_host_dimensions_fail_before_shaping() {
        let mut measure = measure();
        for size in [0.0, -1.0, f32::NAN, f32::INFINITY, MAX_COORD + 1.0] {
            assert_eq!(
                measure.measure("text", TextStyle { size, bold: false }, None),
                Err(MeasureError)
            );
        }
        for width in [0.0, -1.0, f32::NAN, f32::INFINITY, MAX_COORD + 1.0] {
            assert_eq!(
                measure.measure(
                    "text",
                    TextStyle {
                        size: 10.0,
                        bold: false
                    },
                    Some(width)
                ),
                Err(MeasureError)
            );
        }
    }

    #[test]
    fn multiline_measurement_uses_the_widest_line_and_combined_height() {
        for (text, width, bold) in [
            ("ab\nc", None, false),
            ("abcd", Some(12.0), false),
            ("abcd", Some(12.0), true),
        ] {
            let style = TextStyle { size: 10.0, bold };
            assert_eq!(measure().measure(text, style, width), Ok([12.0, 26.0]));
        }
    }

    /// The no-op font's characters are 0.6 em and its line 1.3 em, so at 10 px 400 characters
    /// wrap at the label width after 341 of 6 px, two 13 px lines.
    #[test]
    fn a_label_past_the_label_width_wraps_at_it() {
        let style = TextStyle {
            size: 10.0,
            bold: false,
        };
        for width in [None, Some(3000.0)] {
            assert_eq!(
                measure().measure(&"x".repeat(400), style, width),
                Ok([MAX_LABEL_WIDTH, 26.0]),
                "{width:?}"
            );
        }
    }

    #[test]
    fn empty_and_blank_lines_keep_line_height_and_oversized_results_fail() {
        let mut measure = measure();
        let style = TextStyle {
            size: 10.0,
            bold: false,
        };
        assert_eq!(measure.measure("", style, None), Ok([0.0, 13.0]));
        assert_eq!(measure.measure("\n", style, None), Ok([0.0, 26.0]));
        assert_eq!(
            measure.measure(
                "a",
                TextStyle {
                    size: MAX_COORD,
                    bold: false
                },
                None
            ),
            Err(MeasureError)
        );
    }
}
