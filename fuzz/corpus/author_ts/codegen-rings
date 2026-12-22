import { defineScene, param, field, math, noise, color, glyph, vec2, num, css, type Cell, type Time, type Params, type CellOut } from "@asciiwall/sdk";

const params = {
  rings: param.int({ default: 4, min: 1, max: 4, label: "Rings" }),
  mode: param.choice({ default: "soft", options: ["soft", "hard", "noise"], label: "Mode" }),
  invert: param.bool({ default: false, label: "Invert" }),
  scale: param.number({ default: 1, min: 0.25, max: 4, step: 0.25, label: "Scale" }),
  unused: param.number({ default: 0, min: 0, max: 1, label: "Unused" }),
};

function ring(r: number, i: int, scale: number): number {
  const d = math.abs(r - num(i + 1) * 0.2 * scale);
  if (d > 0.1) return 0;
  return 1 - d * 10;
}

const rings = (c: Cell, t: Time, p: Params<typeof params>): CellOut => {
  const r = math.length(c.pos);
  if (r > 1.5) return { intensity: 0 };
  const weights: [number, number, number, number] = [1, 0.75, 0.5, 0.25];
  let total = 0;
  for (let i = 0; i < p.rings; i++) {
    const w = weights[i];
    const v = ring(r, i, p.scale) * w;
    if (v >= 0.99) return { intensity: 1, glyph: glyph.ramp(1) };
    total = total + v;
  }
  let level = p.mode === "noise" ? noise.fbm2(c.pos * 4, 3) : total;
  if (p.mode === "hard") level = math.step(0.5, level);
  if (p.invert == true) level = 1 - level;
  const spin = math.rotate2(vec2(level, 0), t.cycle(8) * math.TAU);
  return { intensity: math.clamp(level, 0, 1), fg: color.mix(css.color("--ink"), color.hex("#ffffffff"), math.abs(spin.y)) };
};

export default defineScene({ id: "rings", params, layers: [field("rings", rings)] });
