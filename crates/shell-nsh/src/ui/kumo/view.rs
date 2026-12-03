//! Kumo's view: one shader box for Kumo and the trail, its word on the card, plain views where no
//! shader draws, and the task that waits for whatever the presenter asked for.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use kumochi_shell_core::presence::kumo::Wake;
use kumochi_shell_core::strings::Strings;
use nsh_base::theme;
use nsh_core::element::desktop::{displays, window_state};
use nsh_core::element::{
    AdaptiveColor, AnyElement, FontWeight, IntoElement, Memo, ParentElement, Signal, Styled, View,
    blocking, color, computed, effect, next_frame, px, reduce_motion, shader, shaders_available,
    signal, spawn, text, timer, timer_until, untracked, view, when,
};
use nsh_core::shader::{Shader, UniformValue};
use nsh_core::time::now;

use super::{Input, Place, Preset, Shown, Stage, Words};
use crate::platform::shell::{DockGeometry, Told};
use crate::ui::theme::{Size, Tone};

const SOURCE: &str = include_str!("../kumo.wgsl");

/// The warm-up (docs/development/kumo.md): this long after the placed dock's first frame, the
/// program draws one transparent point for this long, so the first peek seldom waits for the GPU.
const WARM_AFTER: Duration = Duration::from_millis(500);
const WARM_FOR: Duration = Duration::from_secs(1);

/// The word's top below the card's.
const WORD_TOP: f32 = 27.0;

/// One of the shader's words from the placement: its name in `kumo.wgsl` and its value.
type Placed = (&'static str, fn(Place) -> [f32; 4]);

const PLACED: [Placed; 4] = [
    ("k", |place| place.k),
    ("p0", |place| place.puffs[0]),
    ("p1", |place| place.puffs[1]),
    ("p2", |place| place.puffs[2]),
];

/// Its palette, from the theme.
const PALETTE: [(&str, Tone); 5] = [
    ("top", Tone::KumoTop),
    ("mid", Tone::KumoMid),
    ("low", Tone::KumoFloor),
    ("ink", Tone::KumoEye),
    ("shadow", Tone::KumoShadow),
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
) -> [AnyElement; 2] {
    let place = computed(move || {
        let width = match preset {
            Some(preset) => Some(theme().number(preset.width.token())?),
            None => None,
        };
        super::place(geometry.get()?, width)
    });
    // Compiled once, by the warm-up or the first peek, whichever comes first.
    let compiled = Rc::new(OnceCell::new());
    let program = move || {
        compiled
            .get_or_init(|| {
                let program = Shader::compile(SOURCE).ok();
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
            move || mounted(facts, place, preset, program()),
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
) -> [AnyElement; 2] {
    let start = now();
    let preset = preset.map(|preset| (preset, preset.facts(start)));
    let compiles = program.is_some();
    // A memo, so a place that moves and still holds the cloud doesn't step the presenter.
    let fits = computed(move || place.with(|place| place.is_some_and(Place::drawn)));
    // Read after the mount too: the platform learns it has no GPU when its first shader mounts.
    let read = move || {
        Input::new(
            preset,
            facts.get(),
            reduce_motion(),
            compiles && shaders_available() && fits.get(),
        )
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
            // The pose's words go as one uniform: the pin copies every uniform at each write.
            let mut cloud = shader().source(program).size_full().uniform("w", move || {
                UniformValue::List(Vec::from(words.get().packed().map(UniformValue::from)))
            });
            for (name, word) in PLACED {
                cloud = cloud.uniform(name, move || place.get().map_or([0.0; 4], word));
            }
            for (name, tone) in PALETTE {
                cloud = cloud.uniform(name, move || color(tint(tone)));
            }
            cloud
                .uniform("reach", move || {
                    place.get().map_or(0.0, |place| place.reach)
                })
                .into_element()
        },
    )
    .otherwise(move || plain(place, words));
    let strings = Strings::english();
    let word = text(move || strings.get(mood.get().word()))
        .absolute()
        .text_center()
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(move || px(theme().number(Size::TextBody.token()).unwrap_or(14.0)))
        .text_color(move || theme().foreground)
        .style_with(move |style| {
            let Some(place) = place.get() else {
                return style.hidden();
            };
            let [left, top, width] = place.card;
            style.left(px(left)).top(px(top + WORD_TOP)).w(px(width))
        });
    let cloud = view()
        .absolute()
        .style_with(move |style| {
            let Some(place) = place.get() else {
                return style.hidden();
            };
            let [left, top, width, height] = place.frame;
            style.left(px(left)).top(px(top)).w(px(width)).h(px(height))
        })
        .child(cloud);
    [cloud.into_element(), word.into_element()]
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
            let darken = 1.0 - words.with(|words| words.pose[3]);
            tint(tone).map(|shade| shade.darken(darken))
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
        let program = Shader::compile(SOURCE).expect("Kumo's shader compiles");
        assert!(
            !program.animated(),
            "it reads no clock, so a still pose draws once"
        );
        let mut declared: Vec<(&str, UniformType)> = program
            .uniforms()
            .iter()
            .map(|field| (&*field.name, field.ty))
            .collect();
        let mut set: Vec<(&str, UniformType)> = PLACED
            .iter()
            .map(|(name, _)| *name)
            .chain(PALETTE.iter().map(|(name, _)| *name))
            .map(|name| (name, UniformType::Vec4))
            .chain([
                ("w", UniformType::Vec4Array(8)),
                ("reach", UniformType::F32),
            ])
            .collect();
        declared.sort_unstable_by_key(|(name, _)| *name);
        set.sort_unstable_by_key(|(name, _)| *name);
        assert_eq!(declared, set);
    }

    #[test]
    fn the_compiler_that_passes_kumo_s_shader_refuses_it_with_one_wrong_type() {
        // The pass above is the validator's the GPU pipeline is built with: the same source
        // with one function returning the wrong type doesn't compile.
        let broken = SOURCE.replacen("fn sq(x: f32) -> f32", "fn sq(x: f32) -> vec2f", 1);
        assert_ne!(broken, SOURCE);
        assert!(Shader::compile(&broken).is_err());
    }
}
