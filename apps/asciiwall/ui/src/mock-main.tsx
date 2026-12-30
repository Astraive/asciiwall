import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App, type DaemonClient, type DaemonStatus } from "./App";
import { Gallery } from "./components/Gallery";
import "./theme/tokens.css";

let state: DaemonStatus["state"] = "live";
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

createRoot(document.getElementById("root")!).render(
    <StrictMode>
        <App daemon={daemon} allowThemeOverride gallery={<Gallery />} />
    </StrictMode>,
);
