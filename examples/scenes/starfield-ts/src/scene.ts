// Starfield, ported from the built-in `starfield` scene (SCN-003) to TypeScript and CSS.
//
// A bounded pool of stars flies towards the viewer. Each star keeps a fixed position in star
// space (x, y) and a depth z; it is drawn at the perspective projection (x / z, y / z) in the
// layer's isotropic world units, so stars stay round on every aspect ratio. Stars spawn
// uniformly over the visible part of the layer at a uniform depth, and are recycled when they
// reach the near plane or leave the screen, exactly like the built-in. The visible half
// extents come from the stylesheet (`--half-width: 50vw`, `--half-height: 50vh`, read in world
// units), so the field fills a portrait, ultrawide or 16:9 screen with the same density.
import { defineScene, param, particles, css, math, vec2, type Rng, type StepCtx, type DrawCtx, type Params } from "@asciiwall/sdk";

const params = {
  count: param.int({ default: 500, min: 1, max: 20000, label: "Stars", group: "Particles" }),
  speed: param.number({ default: 0.5, min: 0, max: 10, step: 0.1, label: "Speed", group: "Motion" }),
  depth: param.number({ default: 20, min: 0.1, max: 100, step: 0.1, label: "Depth", group: "Projection" }),
  color: param.color({ default: "#d8e8ffff", label: "Star colour", group: "Appearance" }),
};

interface Star { x: number; y: number; z: number }

// The near plane, as in the built-in.
const NEAR = 0.1;
// Steps of the ten-glyph ramp in style.css: brightness is quantised like the built-in.
const RAMP_STEPS = 9;
// Pointer parallax: near stars shift more than far ones. Zero without pointer consent.
const PARALLAX = 0.04;
// Holding the primary button warps the field four times faster, like the built-in.
const BUTTON_WARP = 4;

function spawn(_slot: int, rng: Rng, p: Params<typeof params>): Star {
  const z = rng.range(NEAR, p.depth);
  return {
    x: rng.range(-1, 1) * css.length("--half-width") * z,
    y: rng.range(-1, 1) * css.length("--half-height") * z,
    z,
  };
}

function update(s: Star, ctx: StepCtx, p: Params<typeof params>): Star | null {
  const boost = ctx.pointer.down ? BUTTON_WARP : 1;
  const z = s.z - p.speed * css.number("--warp") * boost * ctx.dt;
  // Recycle at the near plane or once the star leaves the screen, like the built-in; the slot
  // respawns on a later step.
  if (z <= NEAR || math.abs(s.x) > css.length("--half-width") * z || math.abs(s.y) > css.length("--half-height") * z) {
    return null;
  }
  return { x: s.x, y: s.y, z };
}

function draw(s: Star, ctx: DrawCtx, p: Params<typeof params>) {
  const k = 1 / s.z;
  // Brightness in ten steps like the built-in: floor(nearness * 9), where nearness runs from 0
  // at the far plane to 1 at the near plane (z stays within (NEAR, depth]).
  const level = math.floor((p.depth - s.z) * RAMP_STEPS / (p.depth - NEAR));
  return {
    pos: vec2((s.x + ctx.pointer.x * PARALLAX) * k, (s.y + ctx.pointer.y * PARALLAX) * k),
    intensity: level / RAMP_STEPS,
    fg: css.color("--star"),
  };
}

export default defineScene({
  id: "starfield-ts",
  params,
  presets: {
    ambient: { count: 500, speed: 0.5, depth: 20, color: "#d8e8ffff" },
    warp: { count: 2000, speed: 3, depth: 50, color: "#ffffffff" },
    still: { count: 500, speed: 0, depth: 20, color: "#d8e8ffff" },
  },
  layers: [
    particles<Star>("stars", { capacity: 20000, active: (p) => p.count, emit: { perStepMax: 256 }, spawn, update, draw }),
  ],
});
