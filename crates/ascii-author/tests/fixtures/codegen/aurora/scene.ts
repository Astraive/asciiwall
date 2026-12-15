import { defineScene, param, field, overlay, builtin, group, math, css, color, type Cell, type Time, type Params, type CellOut } from "@asciiwall/sdk";

const params = {
  speed: param.number({ default: 1, min: 0, max: 4, step: 0.1, label: "Speed", group: "Motion" }),
  tint: param.color({ default: "#7fe0c0ff", label: "Tint" }),
};

const aurora = (c: Cell, t: Time, p: Params<typeof params>): CellOut => {
  const band = math.sin(c.pos.x * 3 + t.cycle(20) * math.TAU) * 0.15;
  const v = math.smoothstep(0.25, 0, math.abs(c.pos.y - band)) * css.number("--glow");
  return { intensity: v, fg: color.mix(css.color("--base"), p.tint, v) };
};

const haze = (c: Cell, t: Time, p: Params<typeof params>): CellOut => {
  return { intensity: math.clamp(0.3 - c.uv.y * 0.3, 0, 1), fg: css.color("--base") };
};

export default defineScene({
  id: "aurora",
  params,
  layers: [
    builtin("sky", "noise-field", { scale: 0.4, speed: 0.2, color: "#10203aff" }),
    group("main", [field("haze", haze), field("aurora", aurora, { class: ["glow"] })]),
    overlay("hud", (o) => o.box({ class: ["corner"] }, [o.clock({ format: "HH:mm" }), o.text("hi")])),
  ],
});
