//! Kumo's view: one shader box for Kumo and the trail, its word on the card, plain views where no
//! shader draws, and the task that waits for whatever the presenter asked for.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;
use std::sync::Weak;
use std::time::Duration;

use kumochi_shell_core::presence::frame_rate::Focus;
use kumochi_shell_core::presence::kumo::Wake;
use nsh_base::theme;
use nsh_core::color::Rgba;
use nsh_core::element::desktop::{displays, window_state};
use nsh_core::element::{
    Accessible, AdaptiveColor, AnyElement, IntoElement, Memo, ParentElement, Signal, Styled, View,
    blocking, color, computed, effect, next_frame, px, reduce_motion, shader, shaders_available,
    signal, spawn, timer, timer_until, untracked, view, when,
};
use nsh_core::shader::{Shader, UniformValue};
use nsh_core::time::now;

use super::{Input, Place, Preset, Shown, Stage, Words};
use crate::platform::shell::{DockGeometry, PeekCopy, Told};
use crate::ui::card;
use crate::ui::motion::Reveal;
use crate::ui::theme::Tone;

const SOURCE: &str = include_str!("../kumo.wgsl");
const GREY_WEIGHT: f32 = 0.333;
const COOL_GREY: [f32; 3] = [0.84, 0.84, 0.95];

fn shader_source() -> String {
    let [r, g, b] = COOL_GREY;
    format!(
        "const GREY_WEIGHT: f32 = {GREY_WEIGHT};\nconst GREY: vec3f = vec3f({r}, {g}, {b});\n{SOURCE}"
    )
}

/// The warm-up (docs/development/kumo.md): this long after the placed dock's first frame, the
/// program draws one transparent point for this long, so the first peek seldom waits for the GPU.
const WARM_AFTER: Duration = Duration::from_millis(500);
const WARM_FOR: Duration = Duration::from_secs(1);

/// The shader's palette from the theme, in the order `kumo.wgsl` indexes it after the placement:
/// top, mid, low, ink and shadow.
const PALETTE: [Tone; 5] = [
    Tone::KumoTop,
    Tone::KumoMid,
    Tone::KumoFloor,
    Tone::KumoEye,
    Tone::KumoShadow,
];

/// The body's base and three lobes as the shader joins them, each a centre and half size in body
/// units, for the plain Kumo.
const SILHOUETTE: [[f32; 4]; 4] = [
    [0.01, 0.19, 0.56, 0.19],
    [-0.542, 0.365, 0.365, 0.365],
    [-0.021, 0.542, 0.542, 0.542],
    [0.5625, 0.333, 0.354, 0.354],
];

/// Kumo on the open peek, mounted and gone with it, and the warm-up before the first one. `facts`
/// are the pump's; a `preset` shows its own instead.
pub(crate) fn on_peek(
    facts: Signal<Told>,
    geometry: Signal<Option<DockGeometry>>,
    preset: Option<Preset>,
    reveal: Reveal,
    copy: Signal<PeekCopy>,
    publish: fn(Weak<u64>),
) -> [AnyElement; 2] {
    let place = computed(move || {
        let geometry = geometry.get()?;
        if geometry.preview.is_some()
            || !reveal.open() && !reveal.panel_requested() && reveal.visible() <= 0.0
        {
            return None;
        }
        let width = match preset {
            Some(preset) => Some(theme().number(preset.width.token())?),
            None => None,
        };
        let (travel, header) = reveal.travel();
        super::place(geometry, width, travel, header)
    });
    // Compiled once, by the warm-up or the first peek, whichever comes first.
    let compiled = Rc::new(OnceCell::new());
    let program = move || {
        compiled
            .get_or_init(|| {
                let program = Shader::compile(&shader_source()).ok();
                if program.is_none() {
                    drop(blocking(|| {
                        tracing::warn!("Kumo's shader didn't compile; drawing the plain Kumo");
                    }));
                }
                program
            })
            .clone()
    };
    // shortcut: the pin's Windows backend opens the GPU device with the blocking `Renderer::new`
    // on the UI thread, so the first shader to mount stalls it once; the warm-up moves that stall
    // off the first peek and can't remove it. Drop the warm-up once the backend opens the device
    // with the pin's async `Renderer::open`.
    // A hidden window's shader draws nothing, so the warm-up waits for the dock's placement and a
    // frame of it. A dock that is placed again warms again.
    let placed = computed(move || geometry.with(Option::is_some));
    let warming = signal(false);
    effect(move || {
        warming.set(false);
        if placed.get() {
            spawn(async move {
                next_frame().await;
                timer(WARM_AFTER).await;
                warming.set(true);
                timer(WARM_FOR).await;
                warming.set(false);
            });
        }
    });
    let warm = program.clone();
    [
        when(
            move || warming.get() && shaders_available(),
            move || {
                warm().map_or_else(
                    || view().into_element(),
                    |program| {
                        let point = shader().source(program).absolute();
                        point.w(px(1.0)).h(px(1.0)).into_element()
                    },
                )
            },
        )
        .into_element(),
        when(
            move || place.with(Option::is_some),
            move || mounted(facts, place, preset, program(), reveal, copy, publish),
        )
        .into_element(),
    ]
}

/// The open peek's Kumo: the stage and its clock, the cloud's box and the word.
fn mounted(
    facts: Signal<Told>,
    place: Memo<Option<Place>>,
    preset: Option<Preset>,
    program: Option<Shader>,
    reveal: Reveal,
    copy: Signal<PeekCopy>,
    publish: fn(Weak<u64>),
) -> [AnyElement; 2] {
    let start = now();
    let compiles = program.is_some();
    // A memo, so a place that moves and still holds the cloud doesn't step the presenter.
    let fits = computed(move || place.with(|place| place.is_some_and(Place::drawn)));
    // Read after the mount too: the platform learns it has no GPU when its first shader mounts.
    let read = move || {
        let mut input = Input::new(
            preset,
            facts.get(),
            reduce_motion(),
            compiles && shaders_available() && fits.get(),
        );
        if reveal.panel_requested() {
            input.focus = Focus::Ambient;
        }
        input
    };
    let first = untracked(read);
    let stage = Rc::new(RefCell::new(Stage::new(first.told.at(start), start)));
    let begun = stage.borrow_mut().step(first, start);
    let (words, mood) = (signal(begun.words), signal(begun.state));
    let show = move |next: Shown| {
        // The pin's write allocates before it compares, so an equal one is skipped here.
        if words.with_untracked(|words| *words != next.words) {
            words.set(next.words);
        }
        if mood.with_untracked(|mood| *mood != next.state) {
            mood.set(next.state);
        }
        next.wake
    };
    effect(move || {
        let (input, refresh) = (read(), refresh());
        let mut wake = show(stage.borrow_mut().step(input, now()));
        let stage = Rc::clone(&stage);
        // This run's task ends at the effect's next run and when the peek closes, so at most one
        // wake is ever pending and a closed peek leaves none.
        spawn(async move {
            loop {
                let now = match wake {
                    Wake::Frame => loop {
                        let at = next_frame().await;
                        if stage.borrow_mut().admits(input, at, refresh) {
                            break at;
                        }
                    },
                    Wake::At(at) => {
                        timer_until(at).await;
                        let now = now();
                        debug_assert!(now >= at, "the wake came on another clock than its timer's");
                        now
                    }
                    Wake::None => return,
                };
                wake = show(stage.borrow_mut().step(input, now));
            }
        });
    });
    let drawn = computed(move || read().shader);
    let cloud = when(
        move || drawn.get(),
        move || {
            let Some(program) = program.clone() else {
                return view().into_element();
            };
            // Every word goes as one uniform: when one bound uniform changes, the pin applies
            // each of them again, on its own copy of them all.
            let cloud = shader().source(program).size_full();
            cloud
                .uniform("w", move || {
                    let placed = place.get().unwrap_or_default();
                    let mut pose = words.get();
                    pose.pose[0] *= 1.0 + placed.squash;
                    pose.pose[1] *= 1.0 - placed.squash;
                    let numbers = pose.packed().into_iter().chain(placed.packed());
                    let palette = PALETTE.map(|tone| color(tint(tone)).into());
                    UniformValue::List(numbers.map(UniformValue::from).chain(palette).collect())
                })
                .into_element()
        },
    )
    .otherwise(move || plain(place, words));
    let lines = computed(move || match preset {
        Some(_) => PeekCopy::preset(mood.get()),
        None => copy.get(),
    });
    let card = computed(move || place.get().map(|p| p.card));
    let cloud = view()
        .absolute()
        .accessibility_elements_hidden(true)
        .opacity(move || reveal.visible())
        .style_with(move |style| {
            let Some(place) = place.get() else {
                return style.hidden();
            };
            let [left, top, width, height] = place.frame;
            style.left(px(left)).top(px(top)).w(px(width)).h(px(height))
        })
        .child(cloud);
    [
        cloud.into_element(),
        card::lines(card, lines, reveal, publish).into_element(),
    ]
}

/// Kumo from plain views, for a machine whose shaders don't draw: the silhouette in one tone and
/// the pose's eyes, still.
fn plain(place: Memo<Option<Place>>, words: Signal<Words>) -> View {
    view()
        .size_full()
        .children(SILHOUETTE.map(|shape| blob(place, words, Tone::KumoMid, move |_| shape)))
        .children([0, 1].map(|eye| blob(place, words, Tone::KumoEye, move |words| words.eyes[eye])))
}

/// One rounded piece of the plain Kumo: `shape`'s centre and half size in body units.
fn blob(
    place: Memo<Option<Place>>,
    words: Signal<Words>,
    tone: Tone,
    shape: impl Fn(&Words) -> [f32; 4] + 'static,
) -> View {
    view()
        .absolute()
        .bg(move || {
            let tint = tint(tone);
            words.with(|words| plain_fill(tint, tone, words))
        })
        .style_with(move |style| {
            let Some(place) = place.get() else {
                return style.hidden();
            };
            let [x, y, unit, _] = place.k;
            let [across, up, half_width, half_height] = shape(&words.get());
            style
                .left(px(x + (across - half_width) * unit))
                .top(px(y - (up + half_height) * unit))
                .w(px(2.0 * half_width * unit))
                .h(px(2.0 * half_height * unit))
                .rounded(px(half_width.min(half_height) * unit))
        })
}

fn tint(tone: Tone) -> AdaptiveColor {
    let theme = theme();
    theme.color(tone.token()).unwrap_or(theme.primary)
}

fn plain_fill(tint: AdaptiveColor, tone: Tone, words: &Words) -> AdaptiveColor {
    let brightness = words.pose[3];
    // The shader puts the eyes over the greyed body, then dims both together.
    let grey = if tone == Tone::KumoEye {
        0.0
    } else {
        words.fx[0]
    };
    if grey <= 0.0 && brightness >= 1.0 {
        return tint;
    }
    tint.map(|shade| {
        let shade = shade.to_rgb();
        let rgb = [shade.r, shade.g, shade.b];
        let mean = (rgb[0] + rgb[1] + rgb[2]) * GREY_WEIGHT;
        let [r, g, b] = std::array::from_fn(|i| {
            (rgb[i] * (1.0 - grey) + mean * COOL_GREY[i] * grey) * brightness
        });
        Rgba { r, g, b, ..shade }.to_hsla()
    })
}

/// The refresh interval of the display the dock is on, or the primary one's, if either tells.
fn refresh() -> Option<Duration> {
    let on = window_state().and_then(|window| window.display);
    let displays = displays();
    let display = displays
        .iter()
        .find(|display| Some(&display.id) == on.as_ref())
        .or_else(|| displays.iter().find(|display| display.primary))?;
    let hertz = display.refresh_rate.filter(|hertz| *hertz >= 1.0)?;
    Some(Duration::from_secs_f32(hertz.recip()))
}

#[cfg(all(test, windows))]
mod tests {
    use nsh_core::shader::UniformType;

    use super::*;

    #[test]
    fn the_shader_compiles_clockless_with_exactly_the_words_the_view_sets_and_their_types() {
        let program = Shader::compile(&shader_source()).expect("Kumo's shader compiles");
        assert!(
            !program.animated(),
            "it reads no clock, so a still pose draws once"
        );
        let declared: Vec<(&str, UniformType)> = program
            .uniforms()
            .iter()
            .map(|field| (&*field.name, field.ty))
            .collect();
        assert_eq!(declared, [("w", UniformType::Vec4Array(18))]);
    }

    #[test]
    fn the_compiler_that_passes_kumo_s_shader_refuses_it_with_one_wrong_type() {
        // The pass above is the validator's the GPU pipeline is built with: the same source
        // with one function returning the wrong type doesn't compile.
        let source = shader_source();
        let broken = source.replacen("fn sq(x: f32) -> f32", "fn sq(x: f32) -> vec2f", 1);
        assert_ne!(broken, source);
        assert!(Shader::compile(&broken).is_err());
    }
}
