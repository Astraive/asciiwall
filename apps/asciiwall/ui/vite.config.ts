import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

export default defineConfig(({ command, mode }) => ({
    plugins: [react()],
    define: {
        "import.meta.env.VITE_IPC": JSON.stringify(
            command === "serve" && mode === "mock" ? "mock" : "tauri",
        ),
    },
    server: {
        host: "127.0.0.1",
        port: 1420,
        strictPort: true,
    },
    test: {
        environment: "jsdom",
    },
}));
