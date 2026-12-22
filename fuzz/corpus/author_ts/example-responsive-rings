// Responsive rings: concentric rings drawn by a per-cell field program.
//
// The program only knows the cell's position in the layer's isotropic world units, so rings
// stay circular on every aspect ratio. Everything that should respond to the screen lives in
// the stylesheet: the outer radius (`--reach`) and ring density (`--density`) change at
// breakpoints, the glow colour is a `color-mix()` of the ink parameter, and `--pulse` is a
// keyframed custom property that moves the rings outwards over time.
import { defineScene, param, field, math, color, css, num, type Cell, type Time, type Params, type CellOut } from "@asciiwall/sdk";

const params = {
  rings: param.int({ default: 6, min: 1, max: 16, label: "Rings", group: "Shape" }),
  sharpness: param.number({ default: 0.6, min: 0, max: 0.95, step: 0.05, label: "Sharpness", group: "Shape" }),
  ink: param.color({ default: "#ffb547ff", label: "Ink", group: "Appearance" }),
};

const rings = (c: Cell, _t: Time, p: Params<typeof params>): CellOut => {
  // Distance from the centre as a fraction of the outer radius.
  const r = math.length(c.pos) / css.number("--reach");
  if (r >= 1) return { intensity: 0 };
  const phase = r * num(p.rings) * css.number("--density") - css.number("--pulse");
  const wave = 0.5 + 0.5 * math.cos(phase * math.TAU);
  // Rings fade towards the rim so the disc never ends on a hard edge.
  const level = math.smoothstep(p.sharpness, 1, wave) * (1 - r * r);
  return { intensity: level, fg: color.mixOklab(css.color("--ink"), css.color("--glow"), level) };
};

export default defineScene({
  id: "responsive-rings",
  params,
  presets: {
    amber: { rings: 6, sharpness: 0.6, ink: "#ffb547ff" },
    fine: { rings: 14, sharpness: 0.85, ink: "#9fd8ffff" },
    soft: { rings: 3, sharpness: 0.1, ink: "#ff7a9cff" },
  },
  layers: [field("rings", rings)],
});
