import {
    act,
    cleanup,
    fireEvent,
    render,
    screen,
    waitFor,
    within,
} from "@testing-library/react";
import axe from "axe-core";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import type { DaemonClient, DaemonStatus } from "./App";

function mockDaemon(initial: DaemonStatus["state"]) {
    let state = initial;
    return {
        status: vi.fn(
            async (): Promise<DaemonStatus> => ({ state, detail: "" }),
        ),
        start: vi.fn(async () => {
            state = "live";
        }),
        setPaused: vi.fn(async (paused: boolean) => {
            state = paused ? "paused" : "live";
        }),
    } satisfies DaemonClient;
}

beforeEach(() => {
    window.history.replaceState(null, "", "/#/home");
});
afterEach(cleanup);

describe("AsciiWall shell", () => {
    it.each([
        ["home", "Home"],
        ["library", "Library"],
        ["scenes", "Scenes"],
        ["customize", "Customize"],
        ["transitions", "Transitions & Playlists"],
        ["templates", "Templates / Create"],
        ["displays", "Displays"],
        ["settings", "Settings"],
        ["about", "About"],
    ])("has no shell accessibility violations on %s", async (route, title) => {
        window.history.replaceState(null, "", `/#/${route}`);
        const { container } = render(<App daemon={mockDaemon("paused")} />);
        await screen.findByRole("heading", { level: 1, name: title });
        await screen.findByRole("button", { name: "Resume wallpaper" });
        const { violations } = await axe.run(container, {
            // jsdom does not render text and cannot measure contrast.
            rules: { "color-contrast": { enabled: false } },
        });
        expect(
            violations.map(({ id, nodes }) => ({
                id,
                targets: nodes.map(({ target }) => target),
            })),
        ).toEqual([]);
    });

    it("only opens the gallery if the mock entry supplied it", () => {
        window.history.replaceState(null, "", "/#/gallery");
        const { rerender } = render(<App daemon={mockDaemon("live")} />);
        expect(
            screen.getByRole("heading", { level: 1, name: "Home" }),
        ).toBeTruthy();
        rerender(
            <App daemon={mockDaemon("live")} gallery={<p>Gallery sample</p>} />,
        );
        expect(
            screen.getByRole("heading", {
                level: 1,
                name: "Component gallery",
            }),
        ).toBeTruthy();
        expect(screen.getByText("Gallery sample")).toBeTruthy();
        expect(
            screen
                .getByRole("link", { name: "Home" })
                .hasAttribute("aria-current"),
        ).toBe(false);
    });

    it("does not direct shell shortcuts outside an open dialog", () => {
        window.history.replaceState(null, "", "/#/gallery");
        render(
            <App
                daemon={mockDaemon("live")}
                gallery={
                    <dialog open aria-label="Edit scene">
                        <input aria-label="Scene name" />
                    </dialog>
                }
            />,
        );
        const name = screen.getByRole("textbox", { name: "Scene name" });
        name.focus();
        fireEvent.keyDown(name, { key: "f", ctrlKey: true });
        expect(document.activeElement).toBe(name);
        fireEvent.keyDown(name, { key: "2", ctrlKey: true });
        expect(window.location.hash).toBe("#/gallery");
    });

    it("shows all nine sections and restores the current route on back and forward", async () => {
        render(<App daemon={mockDaemon("live")} />);
        const nav = screen.getByRole("navigation", { name: "Main navigation" });
        const groups = [
            ["Wallpaper", "Home", "Library", "Scenes"],
            [
                "Make it yours",
                "Customize",
                "Transitions & Playlists",
                "Templates / Create",
            ],
            ["System", "Displays", "Settings", "About"],
        ] as const;
        for (const [label, ...titles] of groups) {
            const group = within(nav).getByRole("list", { name: label });
            expect(
                within(group)
                    .getAllByRole("link")
                    .map((link) => link.textContent),
            ).toEqual(titles);
        }

        const library = within(nav).getByRole("link", { name: "Library" });
        const home = within(nav).getByRole("link", { name: "Home" });
        fireEvent.click(library);
        await screen.findByRole("heading", { level: 1, name: "Library" });
        expect(window.location.hash).toBe("#/library");
        expect(library.getAttribute("aria-current")).toBe("page");
        expect(home.hasAttribute("aria-current")).toBe(false);

        window.history.back();
        await screen.findByRole("heading", { level: 1, name: "Home" });
        expect(home.getAttribute("aria-current")).toBe("page");

        window.history.forward();
        await screen.findByRole("heading", { level: 1, name: "Library" });
        expect(library.getAttribute("aria-current")).toBe("page");
    });

    it("keeps shortcuts in the window and can skip navigation without changing the route", async () => {
        render(<App daemon={mockDaemon("live")} />);
        expect(fireEvent.keyDown(window, { key: "9", ctrlKey: true })).toBe(
            false,
        );
        await screen.findByRole("heading", { level: 1, name: "About" });
        expect(window.location.hash).toBe("#/about");
        expect(document.activeElement).toBe(screen.getByRole("main"));

        expect(fireEvent.keyDown(window, { key: "f", ctrlKey: true })).toBe(
            false,
        );
        const search = screen.getByRole("searchbox", {
            name: "Search settings sections",
        });
        expect(document.activeElement).toBe(search);
        expect(window.location.hash).toBe("#/about");
        fireEvent.change(search, { target: { value: "playlists" } });
        const matches = screen.getByRole("list", { name: "Matching sections" });
        fireEvent.click(
            within(matches).getByRole("link", {
                name: "Transitions & Playlists",
            }),
        );
        await screen.findByRole("heading", {
            level: 1,
            name: "Transitions & Playlists",
        });

        const skip = screen.getByRole("link", { name: "Skip to main content" });
        skip.focus();
        fireEvent.click(skip);
        expect(document.activeElement).toBe(screen.getByRole("main"));
        expect(window.location.hash).toBe("#/transitions");
    });

    it("starts a stopped wallpaper from the banner and reads the resulting status", async () => {
        const daemon = mockDaemon("stopped");
        render(<App daemon={daemon} />);
        const banner = await screen.findByRole("region", {
            name: "Wallpaper is not running",
        });
        fireEvent.click(
            within(banner).getByRole("button", { name: "Start wallpaper" }),
        );

        await screen.findByRole("button", { name: "Pause wallpaper" });
        expect(daemon.start).toHaveBeenCalledTimes(1);
        expect(
            screen.queryByRole("region", { name: "Wallpaper is not running" }),
        ).toBeNull();
        expect(
            screen.getByRole("status", { name: "Wallpaper status" })
                .textContent,
        ).toBe("Live");
    });

    it("reports a failed status read without claiming the wallpaper is stopped or disconnected", async () => {
        const daemon = mockDaemon("live");
        daemon.status.mockRejectedValueOnce(
            new Error("native transport error"),
        );
        render(<App daemon={daemon} />);

        const banner = await screen.findByRole("region", {
            name: "Couldn’t check wallpaper status",
        });
        expect(
            screen.queryByRole("button", { name: "Start wallpaper" }),
        ).toBeNull();
        expect(
            screen.queryByText("Disconnected from the wallpaper service"),
        ).toBeNull();
        fireEvent.click(
            within(banner).getByRole("button", { name: "Refresh status" }),
        );
        await screen.findByRole("button", { name: "Pause wallpaper" });
    });

    it("distinguishes a reported disconnect from a failed status read", async () => {
        render(<App daemon={mockDaemon("disconnected")} />);

        await screen.findByRole("region", {
            name: "Disconnected from the wallpaper service",
        });
        expect(
            screen.getByRole("status", { name: "Wallpaper status" })
                .textContent,
        ).toBe("Disconnected");
        expect(
            screen.queryByRole("button", { name: "Start wallpaper" }),
        ).toBeNull();
        expect(
            screen.queryByText("Couldn’t check wallpaper status"),
        ).toBeNull();
    });

    it("resumes and pauses using the status reported after each command", async () => {
        const daemon = mockDaemon("paused");
        render(<App daemon={daemon} />);

        fireEvent.click(
            await screen.findByRole("button", { name: "Resume wallpaper" }),
        );
        const pause = await screen.findByRole<HTMLButtonElement>("button", {
            name: "Pause wallpaper",
        });
        await waitFor(() => expect(pause.disabled).toBe(false));
        fireEvent.click(pause);
        await screen.findByRole("button", { name: "Resume wallpaper" });
        expect(daemon.setPaused.mock.calls).toEqual([[false], [true]]);
        expect(
            screen.getByRole("status", { name: "Wallpaper status" })
                .textContent,
        ).toBe("Paused");
    });

    it("checks for reconnection when the window becomes visible", async () => {
        vi.useFakeTimers();
        const visibility = vi
            .spyOn(document, "hidden", "get")
            .mockReturnValue(false);
        const daemon = mockDaemon("live");
        daemon.status.mockResolvedValueOnce({
            state: "disconnected",
            detail: "",
        });
        try {
            render(<App daemon={daemon} />);
            await act(async () => {});
            expect(
                screen.getByRole("status", { name: "Wallpaper status" })
                    .textContent,
            ).toBe("Disconnected");

            visibility.mockReturnValue(true);
            fireEvent(document, new Event("visibilitychange"));
            await act(async () => {
                await vi.advanceTimersByTimeAsync(10000);
            });
            expect(
                screen.getByRole("status", { name: "Wallpaper status" })
                    .textContent,
            ).toBe("Disconnected");

            visibility.mockReturnValue(false);
            await act(async () => {
                fireEvent(document, new Event("visibilitychange"));
            });
            expect(
                screen.getByRole("status", { name: "Wallpaper status" })
                    .textContent,
            ).toBe("Live");
        } finally {
            cleanup();
            visibility.mockRestore();
            vi.useRealTimers();
        }
    });

    it("shows a failed command separately and keeps the confirmed pause state", async () => {
        const daemon = mockDaemon("paused");
        daemon.setPaused.mockRejectedValueOnce(new Error("resume failed"));
        render(<App daemon={daemon} />);

        fireEvent.click(
            await screen.findByRole("button", { name: "Resume wallpaper" }),
        );
        const alert = await screen.findByRole("alert");
        expect(alert.textContent).toContain("Couldn’t resume wallpaper.");
        await waitFor(() => {
            const resume = screen.getByRole<HTMLButtonElement>("button", {
                name: "Resume wallpaper",
            });
            expect(resume.disabled).toBe(false);
        });
        expect(
            screen.getByRole("status", { name: "Wallpaper status" })
                .textContent,
        ).toBe("Paused");
    });
});
