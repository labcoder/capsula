// Kumo as the round-3 design draws it: three circles and a base joined with a smooth minimum on a
// flat floor, a dome normal, one key light, the top-to-floor ramp, pill eyes, the inner light, its
// halo and the light and shadow it throws on its perch, rain, and the trail's three puffs. No
// noise, no textures and no clock: every word is the presenter's pose (kumo.rs), so a still pose is
// drawn once. Points are the view box's, y down; body units put the floor at 0 with y up.

struct Uniforms {
  w: array<vec4f, 18>, // every word, one write a step, in the order below
}

// The pose's words in `w`, as `Words::packed` orders them.
const POSE: i32 = 0;   // stretch x, y; lift; brightness
const EYE_L: i32 = 1;  // centre x, y; half width, half height
const LID_L: i32 = 2;  // lid, smile, droop
const EYE_R: i32 = 3;
const LID_R: i32 = 4;
const LIGHT: i32 = 5;  // the inner light's colour and strength
const GLOW: i32 = 6;   // its centre x, y and radius; the rim's strength
const FX: i32 = 7;     // grey mix, mouth, rain, the rain's seconds
// The placement's, as `Place::packed` orders them.
const K: i32 = 8;      // floor centre x, y in the box; points per body unit; the perch's top above the floor
const REACH: i32 = 9;  // x: how far the box rises above the floor, body units
const PUFF: i32 = 10;  // the trail's three puffs, each: floor centre x, y; points per unit; alpha
// The palette, from the theme.
const TOP: i32 = 13;
const MID: i32 = 14;
const LOW: i32 = 15;
const INK: i32 = 16;
const SHADOW: i32 = 17;

const KEY: vec3f = vec3f(-0.4511, 0.7018, 0.5514);
const GREY: vec3f = vec3f(0.84, 0.84, 0.95);

fn sq(x: f32) -> f32 { return x * x; }
fn smin(a: f32, b: f32, k: f32) -> f32 { let h = max(k - abs(a - b), 0.0) / k; return min(a, b) - h * h * k * 0.25; }
fn smax(a: f32, b: f32, k: f32) -> f32 { return -smin(-a, -b, k); }
fn sd_box(p: vec2f, b: vec2f, r: f32) -> f32 { let q = abs(p) - b + r; return length(max(q, vec2f(0.0))) + min(max(q.x, q.y), 0.0) - r; }
// 1 before `a`, 0 after `b`.
fn fade(a: f32, b: f32, x: f32) -> f32 { return 1.0 - smoothstep(a, b, x); }

// The icon's silhouette: a base and three lobes, 1 unit is half the icon's width.
fn sd_body_k(p: vec2f, k: f32, kf: f32) -> f32 {
  var d = sd_box(p - vec2f(0.01, 0.19), vec2f(0.56, 0.19), 0.02);
  d = smin(d, length(p - vec2f(-0.542, 0.365)) - 0.365, k);
  d = smin(d, length(p - vec2f(-0.021, 0.542)) - 0.542, k);
  d = smin(d, length(p - vec2f(0.5625, 0.333)) - 0.354, k);
  return smax(d, -p.y, kf);
}
fn sd_body(p: vec2f) -> f32 { return sd_body_k(p, 0.05, 0.03); }
// The same body with its creases melted, so the light rolls over the lobes without seams.
fn sd_soft(p: vec2f) -> f32 { return sd_body_k(p, 0.3, 0.16); }

// `c` over `a` at `cover`, which a light stronger than 1 can push past it.
fn over(a: vec4f, c: vec3f, cover: f32) -> vec4f {
  let al = clamp(cover, 0.0, 1.0);
  return vec4f(a.rgb * (1.0 - al) + c * al, a.a * (1.0 - al) + al);
}
fn greyed(c: vec3f) -> vec3f { return mix(c, vec3f(dot(c, vec3f(0.333))) * GREY, uniforms.w[FX].x); }

// The lit surface at `p`, `d0` from the body's edge, with the inner light at `strength`.
fn lit(p: vec2f, d0: f32, strength: f32) -> vec3f {
  let glow = uniforms.w[GLOW];
  let e = 0.03;
  let ds = sd_soft(p);
  let gx = (sd_soft(p + vec2f(e, 0.0)) - ds) / e;
  let gy = (sd_soft(p + vec2f(0.0, e)) - ds) / e;
  let t = clamp(-min(d0, ds + 0.02) / 0.36, 0.0, 1.0);
  let h = sqrt(t * (2.0 - t));
  let n = normalize(vec3f(gx * (1.0 - h), gy * (1.0 - h), 0.35 + h));
  let diffuse = clamp((dot(n, KEY) + 0.6) / 1.6, 0.0, 1.0);
  let height = clamp((p.y + 0.2 * n.y) / 1.05, 0.0, 1.0);
  var base = mix(uniforms.w[LOW].rgb, uniforms.w[MID].rgb, smoothstep(0.0, 0.5, height));
  base = mix(base, uniforms.w[TOP].rgb, smoothstep(0.38, 0.95, height));
  let rim = (1.0 - h) * (1.0 - h) * (1.0 - h) * 0.5 * clamp(0.5 + 0.5 * (n.x * KEY.x + n.y * KEY.y), 0.0, 1.0);
  var c = base * (0.74 + 0.34 * diffuse);
  c = c + min(rim * glow.w, 1.0) * (vec3f(1.0) - c);
  // Light from inside: a soft spot where the presenter puts it takes the light's colour.
  let off = p - glow.xy;
  let spot = exp(-dot(off, off) / max(glow.z * glow.z, 0.0001));
  c = mix(c, mix(uniforms.w[LIGHT].rgb, vec3f(1.0), 0.22 * h), clamp(strength * spot * (0.22 + 0.5 * h), 0.0, 1.0));
  return greyed(clamp(c, vec3f(0.0), vec3f(1.0)));
}

fn shade(uv: vec2f) -> vec4f {
  let px = uv * nsh.size;
  let dpr = nsh.scale;
  let pose = uniforms.w[POSE];
  let fx = uniforms.w[FX];
  let light = uniforms.w[LIGHT].rgb;
  // A pulse and a voice lift the strength past 1: it stays whole until it is a cover.
  let strength = max(uniforms.w[LIGHT].a, 0.0);
  let on = pose.w;
  var acc = vec4f(0.0);
  if (on <= 0.003) { return acc; }

  for (var i = 0; i < 3; i++) {
    let k = uniforms.w[PUFF + i];
    if (k.w <= 0.003) { continue; }
    let p = vec2f(px.x - k.x, k.y - px.y) / k.z;
    if (abs(p.x) > 1.4 || p.y < -0.4 || p.y > 1.5) { continue; }
    let d = sd_body(p);
    let cover = clamp(0.5 - d * k.z * dpr, 0.0, 1.0);
    acc = over(acc, light, strength * 0.3 * exp(-max(d, 0.0) * 7.0) * (1.0 - cover) * k.w * on);
    if (cover > 0.0) { acc = over(acc, lit(p, d, strength * 0.7), cover * k.w * on * 0.94); }
  }

  let k = uniforms.w[K];
  let reach = uniforms.w[REACH].x;
  let u = k.z;
  let q = vec2f(px.x - k.x, k.y - px.y) / u;
  let aa = 1.0 / (u * dpr);
  if (abs(q.x) < 2.2 && q.y > -1.2 && q.y < 2.5) {
    let p = vec2f(q.x / pose.x, (q.y - pose.z) / pose.y);
    let d0 = sd_body(p);
    let cover = clamp(0.5 - d0 * min(pose.x, pose.y) / aa, 0.0, 1.0);
    // What Kumo sits on catches its shadow and its light.
    let perch = fade(k.w - 0.03, k.w + 0.03, q.y);
    let sh = sq(q.x / (0.62 * (1.0 - 0.5 * pose.z))) + sq((q.y + 0.02) / 0.09);
    acc = over(acc, uniforms.w[SHADOW].rgb, 0.38 * fade(0.2, 1.0, sh) * perch * on);
    // Light fades to nothing before the edge of the box that is drawn.
    let win = fade(1.2, 2.05, abs(q.x)) * smoothstep(-1.05, -0.4, q.y) * fade(reach - 0.65, reach, q.y);
    let thrown = exp(-length(vec2f(q.x * 0.75, (q.y + 0.04) * 1.3)) * 2.6) * perch;
    let halo = exp(-max(d0 * min(pose.x, pose.y), 0.0) * 7.0);
    acc = over(acc, light, strength * 0.55 * thrown * win * (1.0 - cover) * on);
    acc = over(acc, light, strength * 0.55 * halo * win * (1.0 - cover) * on);
    if (fx.z > 0.01) {
      for (var i = 0; i < 4; i++) {
        let fi = f32(i);
        let ph = fract(fx.w * 0.7 + fi * 0.37);
        let r = q - vec2f(-0.42 + 0.28 * fi + 0.05 * sin(fi * 5.0), -0.1 - ph * 0.4);
        let dd = length(vec2f(r.x, r.y - clamp(r.y, 0.0, 0.09))) - 0.024 * (1.0 - 0.4 * smoothstep(0.0, 0.09, r.y));
        acc = over(acc, mix(light, vec3f(1.0), 0.35), clamp(0.5 - dd / aa, 0.0, 1.0) * fx.z * sin(3.1416 * ph) * on);
      }
    }
    if (cover > 0.0) {
      let body = lit(p, d0, strength);
      var eyes = array<vec4f, 2>(uniforms.w[EYE_L], uniforms.w[EYE_R]);
      var lids = array<vec4f, 2>(uniforms.w[LID_L], uniforms.w[LID_R]);
      var ink = 0.0;
      for (var i = 0; i < 2; i++) {
        let side = f32(i) * 2.0 - 1.0;
        let eye = eyes[i];
        let lid = lids[i];
        let ep = p - eye.xy;
        let ew = eye.z + 0.022 * lid.y;
        // The lid comes down 1.6 half heights when shut, and its droop lowers the outer corner.
        let slope = 0.9 * lid.z;
        let cut = (ep.y - eye.w * (1.0 - 1.6 * lid.x) + side * slope * ep.x) / sqrt(1.0 + slope * slope);
        var d = max(sd_box(ep, vec2f(ew, eye.w), min(ew, eye.w)), cut);
        // A smile is the pill with a circle bitten from below.
        d = mix(d, max(d, 0.085 - length(ep + vec2f(0.0, 0.07))), lid.y);
        ink = max(ink, clamp(0.5 - d / aa, 0.0, 1.0));
      }
      let face = (eyes[0].xy + eyes[1].xy) * 0.5;
      let mh = 0.012 + 0.035 * fx.y;
      let m = sd_box(p - vec2f(face.x * 0.5, 0.2 + (face.y - 0.4) * 0.5), vec2f(0.04, mh), min(0.04, mh));
      ink = max(ink, clamp(0.5 - m / aa, 0.0, 1.0) * min(fx.y * 6.0, 1.0));
      acc = over(acc, mix(body, uniforms.w[INK].rgb, ink) * on, cover);
    }
  }
  // NativeShell takes straight colour and premultiplies it itself.
  if (acc.a <= 0.0) { return vec4f(0.0); }
  return vec4f(acc.rgb / acc.a, acc.a);
}
