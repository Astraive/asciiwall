import { defineScene, param, particles, css, math, vec2, type Rng, type StepCtx, type DrawCtx } from "@asciiwall/sdk";

const params = {
  count: param.int({ default: 500, min: 1, max: 20000, label: "Stars", group: "Field" }),
  speed: param.number({ default: 0.5, min: 0, max: 10, step: 0.1, label: "Speed", group: "Motion" }),
  depth: param.number({ default: 20, min: 0.1, max: 100, step: 0.1, label: "Depth", group: "Field" }),
  color: param.color({ default: "#d8e8ffff", label: "Star colour", group: "Look" }),
};

interface Star { x: number; y: number; z: number }

const NEAR = 0.1;

function spawn(_slot: int, rng: Rng, p: typeof params.$values): Star {
  // Uniform over the world square; depth uniform over (NEAR, depth].
  return { x: rng.range(-1, 1), y: rng.range(-1, 1), z: rng.range(NEAR, p.depth) };
}

function project(s: Star, ctx: StepCtx | DrawCtx): vec2 {
  const k = 1 / s.z;
  // Parallax towards the pointer; ctx.pointer is zero without consent.
  return vec2(s.x * k + ctx.pointer.x * 0.04 * k, s.y * k + ctx.pointer.y * 0.04 * k);
}

function update(s: Star, ctx: StepCtx, p: typeof params.$values): Star | null {
  const z = s.z - p.speed * css.number("--warp") * ctx.dt;
  const next = { x: s.x, y: s.y, z };
  if (z <= NEAR) return null;
  return next;
}

function draw(s: Star, ctx: DrawCtx, p: typeof params.$values) {
  return { pos: project(s, ctx), intensity: math.clamp(1 - s.z / p.depth, 0, 1), fg: css.color("--star") };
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
