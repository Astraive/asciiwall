import { access } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

export const root = fileURLToPath(new URL("../", import.meta.url));
export const routes = [
    ["home", "Home"],
    ["library", "Library"],
    ["scenes", "Scenes"],
    ["customize", "Customize"],
    ["transitions", "Transitions & Playlists"],
    ["templates", "Templates / Create"],
    ["displays", "Displays"],
    ["settings", "Settings"],
    ["about", "About"],
    ["gallery", "Component gallery"],
];
export const themes = ["amber", "high-contrast"];
export const homeFixtures = [
    ["paused", "Paused"],
    ["preview-only", "Preview only"],
    ["static-fallback", "Static fallback"],
    ["disconnected", "Disconnected"],
    ["stopped", "Stopped"],
    ["two-displays", "Live"],
];

export async function edgeExecutable() {
    for (const path of [
        process.env.EDGE_BIN,
        ...[process.env["ProgramFiles(x86)"], process.env.ProgramFiles]
            .filter(Boolean)
            .map((directory) =>
                join(
                    directory,
                    "Microsoft",
                    "Edge",
                    "Application",
                    "msedge.exe",
                ),
            ),
    ]) {
        if (!path) continue;
        try {
            await access(path);
            return path;
        } catch {
            // Try the next location.
        }
    }
    throw new Error(
        "Microsoft Edge was not found; set EDGE_BIN to its executable path.",
    );
}
