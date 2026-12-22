// Clock overlay: a flex-laid-out clock and date over the built-in `noise-field` layer.
//
// No program runs per frame: the background is the engine's native noise field and the
// overlay is a widget tree (boxes, text and clocks) laid out by the CSS flex subset. The
// stylesheet places the panel, sizes the type with the viewport and stacks the panel
// vertically on portrait screens.
import { defineScene, param, builtin, overlay } from "@asciiwall/sdk";

const params = {
  accent: param.color({ default: "#ffb547ff", label: "Accent", group: "Appearance" }),
};

export default defineScene({
  id: "clock-overlay",
  params,
  presets: {
    amber: { accent: "#ffb547ff" },
    ice: { accent: "#9fd8ffff" },
  },
  layers: [
    builtin("backdrop", "noise-field", { scale: 0.35, speed: 0.15, color: "#1b2a40ff" }),
    overlay("panel", (o) =>
      o.box({ class: ["frame"] }, [
        o.box({ class: ["card"] }, [
          o.clock({ id: "time", format: "HH:mm" }),
          o.box({ class: ["meta"] }, [
            o.clock({ id: "date", format: "yyyy-MM-dd" }),
            o.text("asciiwall", { class: ["brand"] }),
          ]),
        ]),
      ]),
    ),
  ],
});
