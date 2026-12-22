import { defineScene, field, overlay, builtin, group, math, type Cell, type Time, type Params, type CellOut } from "@asciiwall/sdk";

const params = {};

const glow = (c: Cell, t: Time, p: Params<typeof params>): CellOut => {
  return { intensity: math.clamp(1 - math.length(c.pos), 0, 1) };
};

export default defineScene({
  id: "hud",
  params,
  layers: [
    group("backdrop", [
      builtin("sky", "noise-field", { scale: 0.4, speed: 0.2, color: "#10203aff" }),
      field("glow", glow, { class: ["soft"] }),
    ]),
    overlay("hud", (o) => o.box({ class: ["corner"] }, [o.clock({ format: "HH:mm" }), o.text("asciiwall")])),
  ],
});
