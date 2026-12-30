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

createRoot(document.getElementById("root")!).render(
    <StrictMode>
        <App daemon={desktopDaemon} />
    </StrictMode>,
);
