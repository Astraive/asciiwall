# Declarative scene schema and execution rules

## Purpose

A scene is a bounded graph of built-in operations, not a program with file/network/system access. v1 includes core generators, local image/video sources, color, passive reactions, trails, and a binary composite. Future generators extend the versioned registry and compatibility metadata rather than being executed as downloaded code.

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "urn:asciiwall:schema:scene:1.0",
  "title": "AsciiWall draft scene 1.0",
  "type": "object",
  "properties": {
    "scene_version": {
      "const": "1.0"
    },
    "seed": {
      "type": "integer",
      "minimum": 0,
      "maximum": 4294967295
    },
    "nodes": {
      "type": "array",
      "items": {
        "oneOf": [
          {
            "type": "object",
            "properties": {
              "id": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9-]{0,63}$"
              },
              "kind": {
                "const": "solid"
              },
              "params": {
                "type": "object",
                "properties": {
                  "color": {
                    "type": "string",
                    "pattern": "^#[0-9a-fA-F]{8}$"
                  }
                },
                "required": [
                  "color"
                ],
                "additionalProperties": false
              }
            },
            "required": [
              "id",
              "kind",
              "params"
            ],
            "additionalProperties": false
          },
          {
            "type": "object",
            "properties": {
              "id": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9-]{0,63}$"
              },
              "kind": {
                "const": "matrix-rain"
              },
              "params": {
                "type": "object",
                "properties": {
                  "density": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 1
                  },
                  "speed": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 10
                  },
                  "trail_cells": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 200
                  },
                  "color": {
                    "type": "string",
                    "pattern": "^#[0-9a-fA-F]{8}$"
                  }
                },
                "required": [
                  "density",
                  "speed",
                  "trail_cells",
                  "color"
                ],
                "additionalProperties": false
              }
            },
            "required": [
              "id",
              "kind",
              "params"
            ],
            "additionalProperties": false
          },
          {
            "type": "object",
            "properties": {
              "id": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9-]{0,63}$"
              },
              "kind": {
                "const": "starfield"
              },
              "params": {
                "type": "object",
                "properties": {
                  "count": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 20000
                  },
                  "speed": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 10
                  },
                  "depth": {
                    "type": "number",
                    "minimum": 0.1,
                    "maximum": 100
                  },
                  "color": {
                    "type": "string",
                    "pattern": "^#[0-9a-fA-F]{8}$"
                  }
                },
                "required": [
                  "count",
                  "speed",
                  "depth",
                  "color"
                ],
                "additionalProperties": false
              }
            },
            "required": [
              "id",
              "kind",
              "params"
            ],
            "additionalProperties": false
          },
          {
            "type": "object",
            "properties": {
              "id": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9-]{0,63}$"
              },
              "kind": {
                "const": "waves"
              },
              "params": {
                "type": "object",
                "properties": {
                  "amplitude": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 10
                  },
                  "frequency": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 20
                  },
                  "speed": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 10
                  },
                  "color": {
                    "type": "string",
                    "pattern": "^#[0-9a-fA-F]{8}$"
                  }
                },
                "required": [
                  "amplitude",
                  "frequency",
                  "speed",
                  "color"
                ],
                "additionalProperties": false
              }
            },
            "required": [
              "id",
              "kind",
              "params"
            ],
            "additionalProperties": false
          },
          {
            "type": "object",
            "properties": {
              "id": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9-]{0,63}$"
              },
              "kind": {
                "const": "noise-field"
              },
              "params": {
                "type": "object",
                "properties": {
                  "scale": {
                    "type": "number",
                    "minimum": 0.01,
                    "maximum": 100
                  },
                  "speed": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 10
                  },
                  "color": {
                    "type": "string",
                    "pattern": "^#[0-9a-fA-F]{8}$"
                  }
                },
                "required": [
                  "scale",
                  "speed",
                  "color"
                ],
                "additionalProperties": false
              }
            },
            "required": [
              "id",
              "kind",
              "params"
            ],
            "additionalProperties": false
          },
          {
            "type": "object",
            "properties": {
              "id": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9-]{0,63}$"
              },
              "kind": {
                "const": "cube-wireframe"
              },
              "params": {
                "type": "object",
                "properties": {
                  "speed": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 10
                  },
                  "scale": {
                    "type": "number",
                    "minimum": 0.05,
                    "maximum": 1
                  },
                  "color": {
                    "type": "string",
                    "pattern": "^#[0-9a-fA-F]{8}$"
                  }
                },
                "required": [
                  "speed",
                  "scale",
                  "color"
                ],
                "additionalProperties": false
              }
            },
            "required": [
              "id",
              "kind",
              "params"
            ],
            "additionalProperties": false
          },
          {
            "type": "object",
            "properties": {
              "id": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9-]{0,63}$"
              },
              "kind": {
                "const": "image-source"
              },
              "params": {
                "type": "object",
                "properties": {
                  "path": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 240,
                    "pattern": "^[a-z0-9][a-z0-9./-]*$"
                  }
                },
                "required": [
                  "path"
                ],
                "additionalProperties": false
              }
            },
            "required": [
              "id",
              "kind",
              "params"
            ],
            "additionalProperties": false
          },
          {
            "type": "object",
            "properties": {
              "id": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9-]{0,63}$"
              },
              "kind": {
                "const": "video-source"
              },
              "params": {
                "type": "object",
                "properties": {
                  "path": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 240,
                    "pattern": "^[a-z0-9][a-z0-9./-]*$"
                  }
                },
                "required": [
                  "path"
                ],
                "additionalProperties": false
              }
            },
            "required": [
              "id",
              "kind",
              "params"
            ],
            "additionalProperties": false
          },
          {
            "type": "object",
            "properties": {
              "id": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9-]{0,63}$"
              },
              "kind": {
                "const": "glyph-color"
              },
              "params": {
                "type": "object",
                "properties": {
                  "color": {
                    "type": "string",
                    "pattern": "^#[0-9a-fA-F]{8}$"
                  },
                  "strength": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 1
                  }
                },
                "required": [
                  "color",
                  "strength"
                ],
                "additionalProperties": false
              }
            },
            "required": [
              "id",
              "kind",
              "params"
            ],
            "additionalProperties": false
          },
          {
            "type": "object",
            "properties": {
              "id": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9-]{0,63}$"
              },
              "kind": {
                "const": "pointer-force"
              },
              "params": {
                "type": "object",
                "properties": {
                  "mode": {
                    "type": "string",
                    "enum": [
                      "attract",
                      "repel"
                    ]
                  },
                  "radius_cells": {
                    "type": "number",
                    "minimum": 0.5,
                    "maximum": 100
                  },
                  "strength": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 5
                  }
                },
                "required": [
                  "mode",
                  "radius_cells",
                  "strength"
                ],
                "additionalProperties": false
              }
            },
            "required": [
              "id",
              "kind",
              "params"
            ],
            "additionalProperties": false
          },
          {
            "type": "object",
            "properties": {
              "id": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9-]{0,63}$"
              },
              "kind": {
                "const": "click-ripple"
              },
              "params": {
                "type": "object",
                "properties": {
                  "radius_cells": {
                    "type": "number",
                    "minimum": 1,
                    "maximum": 100
                  },
                  "duration_ms": {
                    "type": "integer",
                    "minimum": 50,
                    "maximum": 5000
                  },
                  "strength": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 3
                  }
                },
                "required": [
                  "radius_cells",
                  "duration_ms",
                  "strength"
                ],
                "additionalProperties": false
              }
            },
            "required": [
              "id",
              "kind",
              "params"
            ],
            "additionalProperties": false
          },
          {
            "type": "object",
            "properties": {
              "id": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9-]{0,63}$"
              },
              "kind": {
                "const": "window-avoid"
              },
              "params": {
                "type": "object",
                "properties": {
                  "margin_cells": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 32
                  },
                  "strength": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 5
                  }
                },
                "required": [
                  "margin_cells",
                  "strength"
                ],
                "additionalProperties": false
              }
            },
            "required": [
              "id",
              "kind",
              "params"
            ],
            "additionalProperties": false
          },
          {
            "type": "object",
            "properties": {
              "id": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9-]{0,63}$"
              },
              "kind": {
                "const": "trails"
              },
              "params": {
                "type": "object",
                "properties": {
                  "decay": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 0.99
                  }
                },
                "required": [
                  "decay"
                ],
                "additionalProperties": false
              }
            },
            "required": [
              "id",
              "kind",
              "params"
            ],
            "additionalProperties": false
          },
          {
            "type": "object",
            "properties": {
              "id": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9-]{0,63}$"
              },
              "kind": {
                "const": "composite"
              },
              "params": {
                "type": "object",
                "properties": {
                  "mode": {
                    "type": "string",
                    "enum": [
                      "over",
                      "add",
                      "multiply"
                    ]
                  },
                  "opacity": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 1
                  }
                },
                "required": [
                  "mode",
                  "opacity"
                ],
                "additionalProperties": false
              }
            },
            "required": [
              "id",
              "kind",
              "params"
            ],
            "additionalProperties": false
          }
        ]
      },
      "maxItems": 128,
      "minItems": 1
    },
    "edges": {
      "type": "array",
      "items": {
        "type": "object",
        "properties": {
          "from": {
            "type": "string",
            "minLength": 1,
            "maxLength": 64
          },
          "to": {
            "type": "string",
            "minLength": 1,
            "maxLength": 64
          },
          "slot": {
            "type": "integer",
            "minimum": 0,
            "maximum": 1
          }
        },
        "required": [
          "from",
          "to",
          "slot"
        ],
        "additionalProperties": false
      },
      "maxItems": 256,
      "minItems": 0
    },
    "output": {
      "type": "string",
      "minLength": 1,
      "maxLength": 64
    },
    "controls": {
      "type": "array",
      "items": {
        "type": "object",
        "properties": {
          "id": {
            "type": "string",
            "pattern": "^[a-z][a-z0-9-]{0,63}$"
          },
          "label": {
            "type": "string",
            "minLength": 1,
            "maxLength": 80
          },
          "setting": {
            "type": "string",
            "enum": [
              "grid.columns",
              "grid.rows",
              "grid.cell-aspect",
              "grid.fit",
              "grid.anchor-x",
              "grid.anchor-y",
              "grid.padding-cells",
              "font.face",
              "font.pixel-size",
              "font.line-spacing",
              "font.letter-spacing",
              "font.antialias",
              "charset.mode",
              "charset.custom",
              "charset.invert",
              "conversion.matcher",
              "conversion.sample",
              "conversion.brightness",
              "conversion.contrast",
              "conversion.gamma",
              "conversion.saturation",
              "conversion.edge-strength",
              "conversion.tone-weight",
              "conversion.shape-weight",
              "conversion.candidate-count",
              "conversion.dither",
              "conversion.dither-strength",
              "conversion.temporal-stability",
              "conversion.cut-threshold",
              "conversion.alpha",
              "color.mode",
              "color.foreground",
              "color.background",
              "color.secondary",
              "color.opacity",
              "color.palette-dither",
              "playback.fps",
              "playback.speed",
              "playback.loop",
              "playback.loop-start-ms",
              "playback.loop-end-ms",
              "playback.resume",
              "playback.loop-transition-ms",
              "scene.seed",
              "scene.time-scale",
              "scene.max-particles",
              "scene.simulation-hz",
              "scene.background-motion",
              "effects.glitch.enabled",
              "effects.glitch.strength",
              "effects.glitch.interval-ms",
              "effects.scanlines.enabled",
              "effects.scanlines.strength",
              "effects.bloom.enabled",
              "effects.bloom.strength",
              "effects.trails.enabled",
              "effects.trails.decay",
              "effects.vignette",
              "effects.noise",
              "interaction.pointer.mode",
              "interaction.pointer.radius-cells",
              "interaction.pointer.strength",
              "interaction.pointer.smoothing-ms",
              "interaction.pointer.max-offset-cells",
              "interaction.click.mode",
              "interaction.click.radius-cells",
              "interaction.click.duration-ms",
              "interaction.click.strength",
              "interaction.click.max-active",
              "interaction.click.cooldown-ms",
              "interaction.window.mode",
              "interaction.window.margin-cells",
              "interaction.window.strength",
              "interaction.window.decay-ms",
              "transition.in",
              "transition.out",
              "transition.duration-ms",
              "transition.easing",
              "transition.direction",
              "transition.on-resume"
            ]
          }
        },
        "required": [
          "id",
          "label",
          "setting"
        ],
        "additionalProperties": false
      },
      "maxItems": 64,
      "minItems": 0
    }
  },
  "required": [
    "scene_version",
    "seed",
    "nodes",
    "edges",
    "output",
    "controls"
  ],
  "additionalProperties": false
}
```

## Scene 1.1 extension: `event-horizon` (SCN-012)

[`scene-1.1.json`](../../crates/ascii-package/schemas/scene-1.1.json) (`urn:asciiwall:schema:scene:1.1`) is scene 1.0 plus one reviewed extension branch, the `event-horizon` source node. Everything else is byte-for-byte the 1.0 contract; `crates/ascii-package/tests/scene_extensions.rs` fails if the two schemas drift. `validate_scene` selects the validator from `scene_version`: `1.0` keeps rejecting `event-horizon` as an unknown kind, `1.1` accepts it, and any other version is `UnsupportedSceneVersion`.

| Parameter | Type | Bounds | Default preset |
| --- | --- | --- | --- |
| `speed` | number | 0..10 inner-disk turns per minute | 4 |
| `inclination` | number | 1..30 degrees above the disk plane | 4 |
| `roll` | number | -20..20 degrees in-frame tilt | -6 |
| `horizon` | number | 0.05..0.4 shadow radius / shorter visual axis | 0.17 |
| `disk_extent` | number | 1.5..12 outer disk radius in shadow radii | 6 |
| `brightness` | number | 0.1..2 | 1 |
| `stars` | number | 0..1 (1 = 3% of sky cells) | 0.35 |
| `twinkle` | number | 0..1 | 0.5 |
| `core_color`, `rim_color` | `#RRGGBBAA` | exactly eight hex digits | `#fff4e2ff`, `#e0782cff` |

All ten parameters are required and no others are allowed. The node is a zero-input source with a character-frame output, consumes no capability feed and declares no signals. Its registry descriptor (`SCENE_EXTENSION_DESCRIPTORS`) names scene version `1.1` and the required engine feature `scene-event-horizon-v1`. `PackageFacts::from_manifest` adds that feature to the implied features, so a host without it reports `feature-unknown`, and `validate_scene_semantics` additionally rejects a manifest that does not list it in `engine.features_required` (`UndeclaredExtensionFeature`), so hosts that only compare declared features also fail closed. The node is motion-sensitive and is suppressed by reduced-motion policy like the other animated generators.

## Scene 1.2 extension: `event-horizon-v2` (SCN-013)

[`scene-1.2.json`](../../crates/ascii-package/schemas/scene-1.2.json) (`urn:asciiwall:schema:scene:1.2`) is scene 1.1 plus one more reviewed source branch, `event-horizon-v2`; `crates/ascii-package/tests/scene_extensions_v2.rs` fails if it drifts from 1.1. `validate_scene` accepts `event-horizon-v2` only in `1.2` documents (1.0 and 1.1 reject it as an unknown kind), and a 1.2 document may still use the v1 `event-horizon` node with its own feature.

| Parameter | Type | Bounds | Default preset |
| --- | --- | --- | --- |
| `speed` | number | 0..10 ISCO turns per minute | 3 |
| `inclination` | number | 1..30 degrees above the disk plane | 6 |
| `roll` | number | -20..20 degrees in-frame tilt | -4 |
| `spin` | string | `counterclockwise` or `clockwise` (seen from above) | `counterclockwise` |
| `horizon` | number | 0.05..0.4 shadow radius / shorter visual axis | 0.2 |
| `disk_inner` | number | 6..20 gravitational radii (6 = ISCO) | 6 |
| `disk_outer` | number | 10..60 gravitational radii, at least `disk_inner + 4` | 20 |
| `temperature` | number | 1500..30000 K peak disk temperature | 5200 |
| `beaming` | number | 0..1 Doppler/redshift strength | 0.8 |
| `exposure` | number | 0.1..4 | 1 |
| `stars` | number | 0..1 | 0.35 |
| `twinkle` | number | 0..1 | 0.5 |
| `quality` | string | `low`, `standard` or `high` | `high` |

All thirteen parameters are required and no others are allowed. The schema cannot express the cross-field rule, so `validate_scene` reports `disk_outer < disk_inner + 4` as a structural error at `$.nodes[i].params.disk_outer`. The registry descriptor names scene version `1.2` and the feature `scene-event-horizon-v2`, which is implied by the node and must be declared in `engine.features_required` exactly like the v1 feature. The node is motion-sensitive.

## Scene 1.3: declarative responsive layout (MON-004)

[`scene-1.3.json`](../../crates/ascii-package/schemas/scene-1.3.json) (`urn:asciiwall:schema:scene:1.3`) is scene 1.2 plus one optional top-level `layout` object. It adds no node kinds; `crates/ascii-package/tests/scene_layout.rs` fails if the 1.3 schema drifts from 1.2 anywhere other than `layout`. Scenes 1.0, 1.1 and 1.2 reject `layout` as an unknown field, and a 1.3 document without `layout` validates and renders exactly like the same document at 1.2. Layout values work like CSS: the engine resolves them against each output's viewport (physical size, DPI scale, safe area), so one document adapts to every screen without per-resolution code. Units, `clamp()`, fit, anchoring and media-query resolution are explained in the [responsive layout reference](../engine/responsive-layout.md) and implemented by the engine layout layer in [`crates/ascii-scene/src/viewport.rs`](../../crates/ascii-scene/src/viewport.rs).

```json
{
  "layout": {
    "fit": "contain",
    "anchor": { "x": "center", "y": "40%" },
    "breakpoints": [
      { "when": { "min_aspect": 2.0 }, "set": { "hole.disk_outer": 26, "sky.count": 900 } },
      { "when": { "orientation": "portrait", "max_width": "1200px" }, "set": { "hole.horizon": 0.3 } },
      { "when": { "min_scale": 1.5, "min_height": "60rem" }, "set": { "sky.speed": 2 } }
    ]
  }
}
```

| Field | Type | Rules |
| --- | --- | --- |
| `fit` | string | `contain`, `cover`, `fill`, `none` or `scale-down`, like CSS `object-fit`. Omitted: the scene's declared default. `fill` is the only non-uniform fit; avoid it for round subjects. |
| `anchor` | object | `{ "x", "y" }`, each `start`, `center`, `end` or `0%`..`100%`, like `object-position`. Omitted: the scene's declared default. |
| `breakpoints` | array | At most 16 entries, applied in order. Later matching entries override earlier ones, like the CSS cascade. |
| `breakpoints[].when` | object | At least one condition; all present conditions must match. `min_aspect`/`max_aspect` (width / height, `0 < a <= 64`), `orientation` (`landscape` or `portrait`; a square viewport matches both), `min_width`/`max_width`/`min_height`/`max_height` as absolute lengths (`px`, `dp`, `rem`, `cells`, for example `"1600px"` or `"120rem"`), and `min_scale`/`max_scale` (DPI scale, 0.5..5, where 1.0 = 96 DPI). Viewport-relative units (`vw`, `vh`, `vmin`, `vmax`, `%`) are rejected, because a query cannot measure the viewport in units of itself. |
| `breakpoints[].set` | object | 1 to 32 overrides of `"<node-id>.<param>": <number>`. |

`validate_scene_document` returns the scene together with its layout (`validate_scene` validates the layout and returns only the scene). Beyond the schema it rejects, as `ErrorKind::Semantic` at `$.layout.breakpoints[i]...`:

- overrides that name an unknown node id, an unknown parameter, or a non-numeric parameter (strings such as colours and enums cannot be overridden);
- values outside the parameter's schema bounds, or non-integral values for integer parameters;
- `min_aspect > max_aspect` or `min_scale > max_scale`;
- `event-horizon-v2` disk overrides where any cascade combination could leave `disk_outer < disk_inner + 4`.

The engine converts the validated layout with `ascii_scene::document_layout`, which returns the effective `SceneLayoutPolicy` (document `fit`/`anchor` over the scene default) and `OwnedBreakpoints::resolve(&layout, "<node-id>.<param>", base)`. Layout adds no capability or engine feature: it never reads pointer, window or system data, and only selects among values the scene schema already admits.

### Migrating from 1.2 to 1.3

1. Change `scene_version` from `"1.2"` to `"1.3"`. Nodes, edges, controls and features are unchanged, and the document renders exactly as before.
2. Optionally add `layout`. Prefer the scene's default fit, and use breakpoints for density or extent changes (for example more stars on ultrawide, or a larger shadow on portrait) instead of separate per-resolution presets.
3. Regenerate previews and receipts if a breakpoint matches the preview layouts.

A host that supports only scenes up to 1.2 reports `scene-version-unsupported` for a 1.3 package. It never ignores `layout` silently. To stay installable on such hosts, keep publishing a 1.2 variant.

## Scene 1.4: compiled program sections (SDK-001)

[`scene-1.4.json`](../../crates/ascii-package/schemas/scene-1.4.json) (`urn:asciiwall:schema:scene:1.4`) is scene 1.3 plus four optional top-level sections (`authoring`, `params`, `style`, `programs`) and three source node kinds (`program-field`, `particle-system`, `overlay-layout`). It is the output format of TypeScript and CSS scene authoring; the design, including the instruction set, the style model and the budgets, is [docs/engine/ts-css-authoring.md](../engine/ts-css-authoring.md#compiled-ir-and-scene-14). `crates/ascii-package/tests/scene_extensions_v3.rs` fails if the 1.4 schema drifts from 1.3 anywhere other than these sections and kinds, if the schema's mnemonic enum differs from the opcode table, or if a schema bound differs from the decoder's limit.

The sections are data, never code (SEC-007). A program is an array of `[mnemonic, operands...]` tuples from the closed IR version 1 opcode table, with structured control flow only (`if`/`else`/`end`, `loop <trips> <counter>`/`end`, `break_if`, `continue_if`) and no jump targets, indirect calls or evaluated strings. The style tables are the compiled cascade of the scene's CSS: typed custom properties, flat `@media`/`@container` condition trees, rules in cascade order, `@keyframes`, animations and transitions. Every value is a closed JSON shape. No CSS text is shipped. All numbers in the new sections are JSON integers: Q16.16 raw values, `i32` or table indices. JSON floats and out-of-range integers are rejected, so encoding is exact and canonical.

| Node kind | Parameters | Feature |
| --- | --- | --- |
| `program-field` | `program`: a `field` program id | `scene-program-v1` |
| `particle-system` | `capacity` (1..20,000), `state` (1..16 unique field names), `spawn`/`update`/`draw` (programs of the matching role), `emit_per_step_max` (1..`capacity`), optional `active_param` (an `int` parameter) | `scene-program-v1` |
| `overlay-layout` | `widgets`: up to 64 `box`/`text`/`clock` widgets in pre-order, the root box first, every other widget naming an earlier box as `parent`, at most 8 deep | `scene-program-v1` |

The `ascii-program` crate owns the IR types, the limits, the opcode and intrinsic tables and the canonical decoder and encoder. For a 1.4 document, `validate_scene` runs these steps in order:

1. It decodes the program node parameters and the four sections with `ascii-program`. Every array length and integer is checked against its limit before the IR is allocated, and each rejection carries the RFC 6901 pointer of the offending value (for example `/programs/0/ops/12/2`) and a stable code (for example `float-literal`, `unknown-mnemonic`, `unbalanced-control`, `limit-exceeded`).
2. It checks the whole document against the closed 1.4 schema.
3. It checks references. Nodes resolve to programs of the right role, programs to declared parameters, custom properties and state fields, and style rules to nodes, widgets, conditions, keyframes, animations and transitions. Ids are unique, and an unreferenced program or condition is dead data and is rejected. A reference failure is `ErrorKind::Semantic`; every other failure is `ErrorKind::Structural`.

| Limit | Value |
| --- | --- |
| Programs per scene | 32 |
| Ops per program / per scene | 4,096 / 16,384 |
| Registers / constants per program | 256 / 1,024 |
| Loop nesting / trip-count product | 3 / 256 |
| Particle capacity per system / per scene | 20,000 / 20,000 |
| Particle state fields | 16 |
| Params / custom properties / style rules / conditions | 64 / 256 / 512 / 256 |
| Keyframes (stops each) / animations / transitions | 32 (16) / 64 / 64 |
| Animated bindings (animated properties over all rule animations, plus transitions; SDK-004) | 64, rejected at `/style` |
| Overlay widgets / nesting depth / text scalars per widget (SDK-005) | 64 / 8 / 128 |

The node kinds and the sections imply the engine feature `scene-program-v1`. `required_scene_features` and `PackageFacts::from_manifest` report it, and a manifest that does not list it in `engine.features_required` fails with `UndeclaredExtensionFeature`. A host without the feature reports `feature-unknown`. Scenes 1.0 to 1.3 reject the new kinds and sections as unknown. A particle pool counts toward the particle budget (and `scene.max-particles`) at its full `capacity`, and its `capacity x fields x 4` bytes count toward the aggregate memory budget. Layout breakpoints cannot override program node parameters; the style tables position and size those nodes instead.

SDK-001 defines the format and its validation. [SDK-002](#scene-14-program-execution-sdk-002) adds typing, cost verification and the VM. SDK-003 adds the CSS compiler that emits the `style` section and the engine's style evaluator, `ascii_scene::style::StyleEngine`. It evaluates the tables at re-layout on the MON-004 layout layer ([as implemented](../engine/ts-css-authoring.md#css-front-end-and-style-evaluator-as-implemented-sdk-003)). Overlay layout is SDK-005.

## Scene 1.4: program execution (SDK-002)

**Status: implemented in the engine crates, not yet advertised by any host.** Design and formulas: [Verifier and VM](../engine/ts-css-authoring.md#verifier-and-vm).

- **Import.** After the reference checks above, `validate_scene` verifies every program in the context of each node that runs it (`ascii_program::verify_scene`). Verification covers:
  - types, structured control and constant trip counts;
  - bindings and role-specific ops and outputs;
  - an exact static cost of at most 8,192 work units per invocation.

  It then runs the grid-independent part of the budget preflight, which rejects particle pools that cannot fit at any grid. A failure is `ErrorKind::Semantic`, with the RFC 6901 pointer of the offending op or operand and a stable code (for example `type-mismatch`, `non-constant-loop`, `trip-product`, `missing-output`, `pointer-capability`, `program-budget`).
- **Capabilities.** A program node whose programs use `ld.pointer` infers `pointer-position`, so a manifest that does not declare it fails like any undeclared capability.
- **Activation.** `ascii_scene::activate_program_from_scene(scene, node_id, &ProgramActivationOptions)` takes the grid, the pointer grant and the catch-up limit. It re-runs the verifier with the granted capabilities, then preflights the activation grid: frame work and activation work within 2^25 work units, program memory within 4 MiB. It returns `ActivatedProgramNode`, from which `field_generator` / `particle_generator` build `ProgramFieldGenerator` / `ParticleSystemGenerator`. Both are sealed `SceneGenerator`s run by `SceneRuntime`, the same path as the built-in generators. A preflight failure is a typed `PreflightError` returned before any allocation.

  The generic `activate_from_scene` still reports program nodes as `NotProcedural`, because program activation needs the grid and the pointer grant before it allocates.
- **Execution.** It is deterministic fixed point:
  - Fields evaluate in MON-004 layout space.
  - Particle pools have fixed capacity and per-slot seeded spawn streams, and the last particle drawn into a cell wins.
  - Fuel is metered against the verified cost.
  - Cancellation is polled at least every 256 cells or 128 particles, and a cancelled or over-fuel frame keeps the last complete frame.
- **Cache identity.** The scene graph node key of `program-field`, `particle-system` and `overlay-layout` hashes the compiled `params`, `style` and `programs` sections and the pinned math table fingerprint, so an edited program never reuses a cached frame.

Evidence:

- `crates/ascii-program/tests/verifier.rs`: one rejecting fixture per verifier rule.
- `crates/ascii-program/tests/vm_determinism.rs`: property tests showing no panic, fuel at most the static cost, and byte-identical reruns.
- `crates/ascii-package/tests/scene_extensions_v3.rs`: import verification and pointer inference.
- `crates/ascii-scene/tests/program_scenes.rs`: exact goldens at 80x25 and 240x68 in debug and release, the 4K budget, preflight rejection, cancellation and fuel.

`scene-program-v1` stays out of `engine_host_profile` until the live wallpaper path activates program layers and runs the SDK-003 style evaluator at each re-layout. Until then, hosts report 1.4 program packages as `feature-unknown` and use the package fallback.

## Graph semantics

All node IDs are unique. Every edge references existing nodes; the output references one existing node. Graphs must be acyclic after sorting and all nodes must contribute to the selected output, preventing hidden unreachable work. Resource allocation is computed before execution.

Source/generator nodes (`solid`, `matrix-rain`, `starfield`, `waves`, `noise-field`, `cube-wireframe`, `image-source`, `video-source`) have no incoming edges. Unary effect nodes have exactly one incoming edge at slot 0. `composite` has exactly two incoming edges, one each at slots 0 and 1; slot 0 is the base and slot 1 the overlay. Duplicate destination slots and outgoing references from missing nodes are invalid.

All nodes produce the documented character-frame contract in v1. An image/video source node includes the shared conversion stage, not an untyped raster socket. Future mixed raster/cell graphs need explicit typed ports and another capability version; do not silently connect unlike buffers.

## FX-015 proposed typed graph and migration examples

**Research proposal only—not part of the draft-v1 schema and not an implementation or approval.** The closed v1 JSON schema above is unchanged. In v1 every node produces the documented character-frame contract; an image/video source contains the shared conversion stage and is not an untyped raster socket. A v1 document containing typed `ports`, bindings, or future capability declarations remains invalid under the current schema. The examples below are fixtures for future design review only and are explicitly non-conforming to v1, including the proposed-valid example.

### Proposed compatibility and arity matrix

Direct connections require exact matching types. `✓` is a candidate compatible pair; `—` is rejected. A conversion between unlike types must be a separately registered, versioned node with explicit typed input/output ports and bounded cost.

| Output type → input type | raster | character-grid | scalar-field | vector-field | impulse-stream | palette | presentation-layer |
| --- | --- | --- | --- | --- | --- | --- | --- |
| raster | ✓ | — | — | — | — | — | — |
| character-grid | — | ✓ | — | — | — | — | — |
| scalar-field | — | — | ✓ | — | — | — | — |
| vector-field | — | — | — | ✓ | — | — | — |
| impulse-stream | — | — | — | — | ✓ | — | — |
| palette | — | — | — | — | — | ✓ | — |
| presentation-layer | — | — | — | — | — | — | ✓ |

| Candidate node arity | Required inputs | Validation |
| --- | --- | --- |
| Source/generator | 0 unless its fixed descriptor explicitly declares inputs | Reject every unexpected incoming edge. |
| Unary effect | 1 input at its declared slot (candidate default slot 0) | Reject missing, duplicate, extra, or type-mismatched slots. |
| Binary operation | 2 inputs at its declared slots (candidate default slots 0 and 1) | Reject missing, duplicate, extra, or type-mismatched slots. |
| Multi-port conversion | Exactly the named inputs in its reviewed descriptor | Check each port independently; never infer conversion from endpoints. |

These arities and type names are design recommendations pending owner approval; the v1 arities above remain the only current contract.

### Proposed-version migration illustration

**Future-version proposal fixture; deliberately non-conforming to draft v1.** This sketch represents a v1 character-frame source extended through a registered conversion into a future typed graph. Names, descriptor version, `scene_version`, and capability key are illustrative and not accepted schema syntax.

```json
{
  "scene_version": "2.0",
  "required_capabilities": ["typed-ports-v1"],
  "seed": 7,
  "nodes": [
    {
      "id": "source",
      "kind": "solid",
      "descriptor_version": 1,
      "params": { "color": "#ffffffff" },
      "outputs": { "frame": "character-grid" }
    },
    {
      "id": "to-raster",
      "kind": "grid-to-raster",
      "descriptor_version": 1,
      "inputs": { "grid": "character-grid" },
      "outputs": { "image": "raster" },
      "params": {}
    },
    {
      "id": "present",
      "kind": "present",
      "descriptor_version": 1,
      "inputs": { "layer": "raster" },
      "outputs": { "layer": "presentation-layer" },
      "params": {}
    }
  ],
  "edges": [
    { "from": "source", "from_port": "frame", "to": "to-raster", "to_port": "grid", "slot": 0 },
    { "from": "to-raster", "from_port": "image", "to": "present", "to_port": "layer", "slot": 0 }
  ],
  "output": { "node": "present", "port": "layer" }
}
```

This is only an internally consistent typed-port sketch: it does not establish those node kinds, descriptors, a schema, or client support. A migration tool could preserve a v1 scene by registering and validating every extension or by baking an unsupported visual effect into ordinary source media, then validating the output against a supported schema. It must not relabel v1 JSON as v2 or silently discard meaning.

### Required v1 rejection examples

Each fragment below is an invalid draft-v1 migration candidate. None is a future-version conformance fixture or evidence of a running validator.

**Richer port / raster-to-cell mismatch:** `ports` is forbidden by v1's closed node object, and a future raster output cannot connect to a v1 character-frame-only node.

```json
{
  "scene_version": "1.0",
  "seed": 7,
  "nodes": [{
    "id": "source",
    "kind": "image-source",
    "params": { "path": "media/source.png" },
    "ports": { "output": "raster" }
  }],
  "edges": [],
  "output": "source",
  "controls": []
}
```

**Unknown node:** a proposed registry entry is not accepted by the fixed v1 kind registry.

```json
{
  "scene_version": "1.0",
  "seed": 7,
  "nodes": [{ "id": "glow", "kind": "third-party-glow", "params": {} }],
  "edges": [],
  "output": "glow",
  "controls": []
}
```

**Cycle:** ordinary graph cycles are invalid in v1 and remain forbidden in the proposed typed graph. FX-015 admits no feedback node or cycle exception; any exception requires a separate future reviewed decision defining the bounded-feedback node and its contract first.

```json
{
  "scene_version": "1.0",
  "seed": 7,
  "nodes": [
    { "id": "a", "kind": "trails", "params": { "decay": 0.5 } },
    { "id": "b", "kind": "trails", "params": { "decay": 0.5 } }
  ],
  "edges": [
    { "from": "a", "to": "b", "slot": 0 },
    { "from": "b", "to": "a", "slot": 0 }
  ],
  "output": "b",
  "controls": []
}
```

**Unbounded history:** no v1 field or proposed extension may request unbounded retained frames or bytes. A future declared cap exceeding checked per-node or aggregate budget also rejects before allocation.

```json
{
  "scene_version": "1.0",
  "seed": 7,
  "nodes": [{
    "id": "trail",
    "kind": "trails",
    "params": { "history_frames": "unbounded" }
  }],
  "edges": [],
  "output": "trail",
  "controls": []
}
```

**Arbitrary expression:** expression text is neither a v1 parameter nor an approved future binding operator and must never be parsed or executed.

```json
{
  "scene_version": "1.0",
  "seed": 7,
  "nodes": [{
    "id": "mapped",
    "kind": "waves",
    "params": {
      "amplitude": 1,
      "frequency": 1,
      "speed": 0,
      "color": "#ffffffff",
      "binding": "sin(pointer.x)"
    }
  }],
  "edges": [],
  "output": "mapped",
  "controls": []
}
```

### Signal-binding proposal and compatibility

**Future-version proposal fixture; deliberately non-conforming to draft v1.** A future binding must carry a fixed signal identifier, its source type/range, an approved host capability identity, permission separation, target type/range, bounded scale/offset/clamp/easing/smoothing/dead-zone operators, and missing-feed behavior. For example, normalized pointer `x` in `[0,1]` could use pointer-position capability to drive a parallax target clamped to `[-4,4]` cells; a missing, stale, denied, or revoked feed yields zero offset/pass-through with no prompt or broader capture. These are candidate bounds pending owner approval, not present v1 behavior.

```json
{
  "scene_version": "2.0",
  "required_capabilities": ["typed-ports-v1", "signal-binding-v1"],
  "seed": 7,
  "nodes": [
    {
      "id": "source",
      "kind": "solid",
      "descriptor_version": 1,
      "params": { "color": "#ffffffff" },
      "outputs": { "frame": "character-grid" }
    },
    {
      "id": "parallax",
      "kind": "cell-parallax",
      "descriptor_version": 1,
      "inputs": { "frame": "character-grid" },
      "outputs": { "frame": "character-grid" },
      "parameter_schema": {
        "offset-x": { "type": "scalar", "unit": "cells", "range": [-4, 4] }
      },
      "params": { "offset-x": 0 }
    }
  ],
  "edges": [
    { "from": "source", "from_port": "frame", "to": "parallax", "to_port": "frame", "slot": 0 }
  ],
  "output": { "node": "parallax", "port": "frame" },
  "bindings": [{
    "id": "pointer-parallax",
    "signal": "pointer.x",
    "source": { "type": "scalar", "range": [0, 1] },
    "capability": "pointer-position",
    "permission": "host-approved-only",
    "target": { "node": "parallax", "parameter": "offset-x", "type": "scalar", "unit": "cells", "range": [-4, 4] },
    "operators": [
      { "kind": "dead-zone", "fraction": 0.02, "range": [0, 0.5] },
      { "kind": "easing", "curve": "smoothstep" },
      { "kind": "scale", "value": 8, "range": [-8, 8] },
      { "kind": "offset", "value": -4, "range": [-8, 8] },
      { "kind": "smoothing", "duration-ms": 100, "range-ms": [0, 2000] },
      { "kind": "clamp", "min": -4, "max": 4 }
    ],
    "missing": "zero-offset-pass-through"
  }]
}
```

This sketch cannot grant permissions: the host capability registry supplies provenance and consent, and package data cannot query or broaden sensors. Existing v1 reaction nodes own their built-in mappings; v1 controls reference approved portable settings keys. Neither is an arbitrary binding language.

An unsupported client rejects a package that requires an unknown schema version or required capability without activating it or changing the current scene. It may ignore an optional extension only if an explicit reviewed fallback is declared and preserves safe behavior. No implicit downgrade, partial execution, plugin, executable package, or JSON escape hatch is permitted. Any later migration to v1 must rewrite using supported v1 nodes or bake an effect and validate the new document.

### FX-015 approval and verification status

**Proposed for review; not approved or implemented.** Product choices still open: final schema/version and capability identifiers; which port types and conversion nodes to support; precise arities and numeric/operator bounds; signal required/optional and stale/revoked behavior; whether a separate future decision should consider bounded feedback at all; per-node resource, reduced-motion, and export policies; and feature-version, node-extension, or baked-fallback selection for each future family. No native limitation is claimed measured: environment-specific native support remains unverified unless separately measured and recorded.

## Behavior without optional feeds

A pointer/click/window node becomes a transparent pass-through when its optional feed is unavailable. Every required manifest capability must be available for activation, even if no node consumes it. A package containing such a node must list every capability it consumes as required or optional. `pointer-force` needs pointer-position; `click-ripple` needs pointer-buttons and usable pointer-position; `window-avoid` needs window-rectangles.

Safe global policy can override scene behavior even when a capability exists. Reduced motion, lock, resource caps, and user-disabled observation always win. Disabling observation blocks pointer and window observation feeds, but does not block a usable local clock. Nodes do not enable their own sensors.

## Controls

The v1 control descriptor exposes labelled references to portable settings. A custom widget or arbitrary code callback is not supported. The renderer/editor gets the setting's type/default/range from the engine registry, so a package cannot relabel a permission grant as a harmless color slider.

Per-node parameter editing is available in the editor through the node schema. A later extended parameter-binding descriptor must define its own type/range checks; it is not implied by this minimal v1 descriptor.

## Bounded execution

Maximum 128 nodes and 256 edges; global cell, particle, decoder, memory, and time budgets also apply. Several individually small nodes can still exceed an aggregate budget. Reject or require a cheaper preset before activation rather than allocating first and hoping the OS kills the worker.

Each node is deterministic for seed, effective settings, normalized input stream, and time, subject to documented floating-point/GPU tolerance. No node may query the OS directly. Host signals enter through a separate capability-filtered event layer.

## Current Rust preflight boundary

`ascii-package` implements a closed v1 descriptor table backed by the checked-in node parameter schema, duplicate-key rejection, graph arity/topology/reachability checks, capability declaration/feed planning, and checked aggregate estimates before execution allocation. It returns a data-only plan; it does not execute nodes, query the host, grant observation, or claim a supported wallpaper runtime.

The semantic activation path consumes the CFG portable registry and explicit renderer-owned resource limits. It does not synthesize missing setting descriptors/defaults or choose particle, decoder, memory, or time caps. The CFG-004–CFG-016 domain descriptors/defaults are now in `ascii-config` and are compared against the portable schema with zero drift. Evidence: `crates/ascii-package/tests/scene_graph_property.rs` (300 generated DAGs accepted with registry arity, base/overlay slots and deterministic order; seven mutation classes per DAG rejected deterministically with a short `$`-rooted location; scene byte bound at 4,194,304 and one over; depth 33 and duplicate keys) and `scene_controls.rs` (end-to-end `validate_scene_semantics` against the full CFG registry, permission-implying labels, duplicate IDs, and application-only settings or callbacks rejected by the closed schema). The documentation example manifest declares optional `pointer-buttons` and `pointer-position`, both capabilities its click-ripple node consumes, and validates as published; the validator still rejects a manifest that omits either. COR-001 exposes frame/raster byte and work-unit budgets, not a calibrated wall-time conversion; work units are not wall-clock milliseconds. Until those authorities exist, controls and a complete activation-time budget cannot be independently certified.