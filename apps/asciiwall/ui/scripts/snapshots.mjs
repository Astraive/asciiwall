import { execFile } from "node:child_process";
import { mkdir, mkdtemp, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import { createServer } from "vite";
import { edgeExecutable, root, routes, themes } from "./browser-fixtures.mjs";

const run = promisify(execFile);
const cases = [
    ...routes.map(([route]) => ({ route, name: route })),
    ...[
        "paused",
        "preview-only",
        "static-fallback",
        "disconnected",
        "stopped",
        "two-displays",
    ].map((state) => ({ route: "home", name: `home-${state}`, state })),
];

const edge = await edgeExecutable();
const output = join(root, "snapshots");
await mkdir(output, { recursive: true });
const server = await createServer({
    root,
    mode: "mock",
    server: { host: "127.0.0.1", port: 0 },
});
try {
    await server.listen();
    const address = server.httpServer?.address();
    if (!address || typeof address === "string")
        throw new Error("Vite did not start on loopback.");
    for (const { route, name, state } of cases) {
        for (const theme of themes) {
            const profile = await mkdtemp(join(tmpdir(), "asciiwall-edge-"));
            const screenshot = join(output, `${name}-${theme}.png`);
            const params = new URLSearchParams({ theme });
            if (state) params.set("state", state);
            try {
                await rm(screenshot, { force: true });
                await run(
                    edge,
                    [
                        "--headless=new",
                        "--no-first-run",
                        "--disable-background-networking",
                        "--window-size=1280,800",
                        "--force-device-scale-factor=1",
                        "--virtual-time-budget=1500",
                        `--user-data-dir=${profile}`,
                        `--screenshot=${screenshot}`,
                        `http://127.0.0.1:${address.port}/#/${route}?${params}`,
                    ],
                    { timeout: 20000, windowsHide: true },
                );
                if ((await stat(screenshot)).size === 0)
                    throw new Error(`Empty screenshot: ${screenshot}`);
                console.log(`${name} ${theme}: ${screenshot}`);
            } finally {
                await rm(profile, {
                    recursive: true,
                    force: true,
                    maxRetries: 10,
                    retryDelay: 100,
                });
            }
        }
    }
} finally {
    await server.close();
}
