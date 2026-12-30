import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

export default defineConfig(({ command, mode }) => ({
    plugins: [
        react(),
        ...(command === "serve" && mode === "mock"
            ? [
                  {
                      name: "mock-settings-entry",
                      // Replace the entry before Vite resolves scripts. Builds never import it.
                      transformIndexHtml: {
                          order: "pre" as const,
                          handler: (html: string) =>
                              html.replace(
                                  "/src/main.tsx",
                                  "/src/mock-main.tsx",
                              ),
                      },
                  },
              ]
            : []),
    ],
    server: {
        host: "127.0.0.1",
        port: 1420,
        strictPort: true,
    },
    test: {
        environment: "jsdom",
    },
}));
