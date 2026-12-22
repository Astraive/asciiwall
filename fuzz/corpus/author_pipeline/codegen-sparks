import { defineScene, param, particles, math, vec2, type Params, type Rng, type StepCtx, type DrawCtx } from "@asciiwall/sdk";

const params = {
  count: param.int({ default: 64, min: 1, max: 256, label: "Sparks" }),
  fall: param.number({ default: 0.5, min: 0, max: 2, step: 0.1, label: "Fall speed" }),
};

interface Spark { x: number; y: number; life: number }

function spawn(_slot: int, rng: Rng, p: Params<typeof params>): Spark {
  return { x: rng.range(-1, 1), y: -1, life: 1 };
}

function update(s: Spark, ctx: StepCtx, p: Params<typeof params>): Spark | null {
  const life = s.life - ctx.dt;
  if (life <= 0) return null;
  return { x: s.x, y: s.y + p.fall * ctx.dt, life };
}

function draw(s: Spark, ctx: DrawCtx, p: Params<typeof params>) {
  return { pos: vec2(s.x, s.y), intensity: math.clamp(s.life, 0, 1) };
}

export default defineScene({
  id: "sparks",
  seed: 7,
  params,
  layers: [
    particles<Spark>("sparks", { capacity: 256, active: (p) => p.count, emit: { perStepMax: 8 }, spawn, update, draw }),
  ],
});
