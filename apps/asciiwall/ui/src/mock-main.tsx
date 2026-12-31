import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App, type DaemonClient, type DaemonStatus } from "./App";
import { Gallery } from "./components/Gallery";
import frame from "./components/fixtures/pulse-grid.json";
import { HomeMirror } from "./home/HomeMirror";
import type { ReadSnapshot } from "./home/useWallpaperMirror";
import "./theme/tokens.css";

const fixture = new URLSearchParams(location.hash.split("?", 2)[1]).get(
    "state",
);
const outputs = [
    { id: "mock-display", label: "Main display" },
    ...(fixture === "two-displays"
        ? [{ id: "mock-portrait", label: "Portrait display" }]
        : []),
];
let state: DaemonStatus["state"] =
    fixture === "paused" ||
    fixture === "preview-only" ||
    fixture === "static-fallback" ||
    fixture === "disconnected" ||
    fixture === "stopped"
        ? fixture
        : "live";
const readSnapshot: ReadSnapshot = async (displayId) => {
    if (state === "disconnected" || state === "stopped")
        return { kind: "disconnected" };
    return displayId === frame.display_id
        ? { kind: "frame", frame }
        : { kind: "not-presented" };
};
const cachedFrame =
    fixture === "disconnected"
        ? undefined
        : { displayId: frame.display_id, frame };
const daemon: DaemonClient = {
    status: async () => ({
        state,
        detail: "Mock wallpaper service for visual testing.",
    }),
    start: async () => {
        state = "live";
    },
    setPaused: async (paused) => {
        state = paused ? "paused" : "live";
    },
};

function MockHomePreview({ state }: { state: DaemonStatus["state"] }) {
    return (
        <HomeMirror
            outputs={outputs}
            readSnapshot={readSnapshot}
            state={state}
            cachedFrame={cachedFrame}
        />
    );
}

createRoot(document.getElementById("root")!).render(
    <StrictMode>
        <App
            daemon={daemon}
            allowThemeOverride
            gallery={<Gallery />}
            HomePreview={MockHomePreview}
        />
    </StrictMode>,
);
