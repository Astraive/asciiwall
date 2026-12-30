import { invoke } from "@tauri-apps/api/core";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import type { DaemonClient, DaemonStatus } from "./App";
import "./theme/tokens.css";

const desktopDaemon: DaemonClient = {
    status: () => invoke<DaemonStatus>("daemon_status"),
    start: () => invoke<void>("start_wallpaper"),
    setPaused: (paused) => invoke<void>("set_wallpaper_paused", { paused }),
};

function createMockDaemon(): DaemonClient {
    let state: DaemonStatus["state"] = "live";
    return {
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
}

const mockMode =
    import.meta.env.DEV &&
    import.meta.env.MODE === "mock" &&
    import.meta.env.VITE_IPC === "mock";
const daemon = mockMode ? createMockDaemon() : desktopDaemon;

createRoot(document.getElementById("root")!).render(
    <StrictMode>
        <App daemon={daemon} allowThemeOverride={mockMode} />
    </StrictMode>,
);
