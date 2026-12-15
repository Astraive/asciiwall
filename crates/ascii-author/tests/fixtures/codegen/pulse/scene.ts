import { defineScene, param, field, math, css, type Cell, type Time, type Params, type CellOut } from "@asciiwall/sdk";

const params = {
  speed: param.number({ default: 1, min: 0, max: 4, step: 0.25, label: "Speed" }),
  tint: param.color({ default: "#ffb547ff", label: "Tint" }),
};

const pulse = (c: Cell, t: Time, p: Params<typeof params>): CellOut => {
  const r = math.length(c.pos);
  const wave = math.sin(r * 6 - t.cycle(4) * math.TAU * p.speed) * 0.5 + 0.5;
  return { intensity: wave * css.number("--gain"), fg: p.tint };
};

export default defineScene({ id: "pulse", params, layers: [field("pulse", pulse)] });
