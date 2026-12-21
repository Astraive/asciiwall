//! The project template `asciiwall init` writes (SDK-009). Every file is data embedded in the
//! CLI, so a new project needs no network, registry or package manager.

/// `src/scene.ts`: a ripple field whose gain comes from the stylesheet. `{{ID}}` is the scene id.
pub(crate) const SCENE_TS: &str = r##"import { defineScene, param, field, math, css, type Cell, type Time, type Params, type CellOut } from "@asciiwall/sdk";

// Parameters appear in the wallpaper settings; values are validated against these bounds.
const params = {
  speed: param.number({ default: 1, min: 0, max: 4, step: 0.25, label: "Speed" }),
  tint: param.color({ default: "#ffb547ff", label: "Tint" }),
};

// A field program runs once per cell per frame. `c.pos` is the cell centre in world units.
const ripple = (c: Cell, t: Time, p: Params<typeof params>): CellOut => {
  const r = math.length(c.pos);
  const wave = math.sin(r * 6 - t.cycle(4) * math.TAU * p.speed) * 0.5 + 0.5;
  return { intensity: wave * css.number("--gain"), fg: p.tint };
};

export default defineScene({ id: "{{ID}}", params, layers: [field("ripple", ripple)] });
"##;

/// `src/style.css`: custom properties the program reads, with responsive overrides.
pub(crate) const STYLE_CSS: &str = r":root {
  --gain: 1;
}

/* Portrait screens get a softer ripple. */
@media (orientation: portrait) {
  #ripple { --gain: 0.75; }
}

@media (prefers-reduced-motion: reduce) {
  #ripple { --gain: 0.5; }
}
";

/// `tsconfig.json`: editor type checking against the embedded SDK types; the build ignores it.
pub(crate) const TSCONFIG: &str = r#"{
  "extends": "./sdk/tsconfig.base.json",
  "include": ["src/**/*.ts"]
}
"#;

/// `tests/scene.tests.json`: golden cases for `asciiwall scene test`.
pub(crate) const SCENE_TESTS: &str = r#"{
  "schema": 1,
  "cases": [
    {
      "name": "landscape",
      "viewport": { "width": 640, "height": 360, "dpr": 1 },
      "ticks": [0, 30]
    },
    {
      "name": "portrait-fast",
      "viewport": { "width": 360, "height": 640, "dpr": 1 },
      "seed": 7,
      "ticks": [15],
      "params": { "speed": 2 }
    }
  ]
}
"#;

/// `.gitignore`: build output is reproducible from the sources.
pub(crate) const GITIGNORE: &str = "/out/\n";

/// `README.md` of a new project.
pub(crate) const README: &str = r"# {{ID}}

An asciiwall scene written in TypeScript and CSS.

- `asciiwall build` compiles `src/` into a verified `out/scene.json` (and `out/scene.map.json`).
- `asciiwall dev` rebuilds on every save and shows the scene in a preview window.
- `asciiwall scene test` renders the cases in `tests/scene.tests.json` and compares them with
  `tests/goldens/` exactly; `asciiwall scene test --update` records them.
- `sdk/` holds the `@asciiwall/sdk` type declarations for your editor
  (`asciiwall scene sdk-types --out sdk` refreshes them after a CLI upgrade).

Nothing in `src/` is executed or shipped: the compiler turns it into declarative scene data.
";
