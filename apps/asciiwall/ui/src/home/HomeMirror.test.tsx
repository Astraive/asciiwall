import {
    act,
    cleanup,
    fireEvent,
    render,
    screen,
    waitFor,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CellSnapshot } from "../components/AsciiCanvas";
import { HomeMirror } from "./HomeMirror";
import type { ReadSnapshot, SnapshotRead } from "./useWallpaperMirror";

const outputs = [
    { id: "left", label: "Left display" },
    { id: "right", label: "Right display" },
];
const leftFrame: CellSnapshot = {
    cols: 1,
    rows: 1,
    glyphs: "L",
    fg: "ffffff",
    bg: "000000",
};
const rightFrame = { ...leftFrame, glyphs: "R" };

function observeCanvasDrawing() {
    const fillText = vi.fn();
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({
        fillRect: vi.fn(),
        fillText,
    } as unknown as CanvasRenderingContext2D);
    return fillText;
}

beforeEach(() => {
    vi.stubGlobal("IntersectionObserver", undefined);
    vi.stubGlobal("matchMedia", undefined);
    vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");
});

afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
});

describe("HomeMirror", () => {
    it("shows a cached still for its own output without polling under reduced motion", () => {
        const draw = observeCanvasDrawing();
        const readSnapshot = vi.fn<ReadSnapshot>();
        render(
            <HomeMirror
                outputs={outputs}
                readSnapshot={readSnapshot}
                state="paused"
                reducedMotion
                cachedFrame={{ displayId: "left", frame: leftFrame }}
            />,
        );
        expect(draw).toHaveBeenCalledWith("L", 0, 7, 8);
        draw.mockClear();
        fireEvent.click(screen.getByRole("radio", { name: "Right display" }));
        expect(
            screen.getByText(/no frame is available for this output/i),
        ).toBeTruthy();
        expect(draw).not.toHaveBeenCalled();
        expect(readSnapshot).not.toHaveBeenCalled();
    });

    it("does not carry painted pixels to another output while paused", async () => {
        const draw = observeCanvasDrawing();
        const readSnapshot = vi.fn<ReadSnapshot>(async (displayId) => ({
            kind: "frame",
            frame: displayId === "left" ? leftFrame : rightFrame,
        }));
        const props = { outputs, readSnapshot };
        const { rerender } = render(<HomeMirror {...props} state="live" />);
        const leftCanvas = screen.getByRole("img", {
            name: "Wallpaper mirror for Left display",
        });
        await waitFor(() => expect(draw).toHaveBeenCalledWith("L", 0, 7, 8));

        rerender(<HomeMirror {...props} state="paused" reducedMotion />);
        expect(screen.getByRole("status").textContent).toContain("Paused");
        expect(
            screen.getByRole("group", { name: "Wallpaper output" }),
        ).toBeTruthy();
        draw.mockClear();
        fireEvent.click(screen.getByRole("radio", { name: "Right display" }));

        const rightCanvas = screen.getByRole("img", {
            name: "Wallpaper mirror for Right display",
        });
        expect(leftCanvas.isConnected).toBe(false);
        expect(rightCanvas).not.toBe(leftCanvas);
        expect(
            screen.getByText(/no frame is available for this output/i),
        ).toBeTruthy();
        expect(draw).not.toHaveBeenCalled();
        expect(readSnapshot).not.toHaveBeenCalledWith("right");

        fireEvent.click(screen.getByRole("button", { name: "Play preview" }));
        await waitFor(() => expect(draw).toHaveBeenCalledWith("R", 0, 7, 8));
        expect(draw).not.toHaveBeenCalledWith("L", 0, 7, 8);
    });

    it("does not start another output read while the previous one is pending", async () => {
        vi.useFakeTimers({
            toFake: ["performance", "setTimeout", "clearTimeout"],
        });
        const draw = observeCanvasDrawing();
        let completeLeft!: (snapshot: SnapshotRead) => void;
        const pendingLeft = new Promise<SnapshotRead>((resolve) => {
            completeLeft = resolve;
        });
        const readSnapshot = vi
            .fn<ReadSnapshot>()
            .mockReturnValueOnce(pendingLeft)
            .mockResolvedValue({ kind: "frame", frame: rightFrame });
        const advance = (ms: number) =>
            act(() => vi.advanceTimersByTimeAsync(ms));

        render(
            <HomeMirror
                outputs={outputs}
                readSnapshot={readSnapshot}
                state="live"
            />,
        );
        await advance(0);
        expect(readSnapshot.mock.calls).toEqual([["left"]]);

        fireEvent.click(screen.getByRole("radio", { name: "Right display" }));
        await advance(250);
        expect(readSnapshot.mock.calls).toEqual([["left"]]);

        await act(async () =>
            completeLeft({ kind: "frame", frame: leftFrame }),
        );
        await advance(249);
        expect(readSnapshot.mock.calls).toEqual([["left"]]);
        expect(draw).not.toHaveBeenCalled();

        await advance(1);
        expect(readSnapshot.mock.calls).toEqual([["left"], ["right"]]);
        expect(draw).toHaveBeenCalledWith("R", 0, 7, 8);
    });

    it("keeps a last known frame visibly stale when the controller disconnects", async () => {
        const draw = observeCanvasDrawing();
        const readSnapshot = vi.fn<ReadSnapshot>(async () => ({
            kind: "frame",
            frame: leftFrame,
        }));
        const props = { outputs, readSnapshot };
        const { rerender } = render(<HomeMirror {...props} state="live" />);
        const canvas = screen.getByRole("img", {
            name: "Wallpaper mirror for Left display",
        });
        await waitFor(() => expect(draw).toHaveBeenCalledWith("L", 0, 7, 8));

        rerender(<HomeMirror {...props} state="disconnected" />);
        const status = screen.getByRole("status");
        expect(status.textContent).toContain("Disconnected");
        expect(status.textContent).toContain("Last known frame (stale)");
        expect(
            screen.getByRole("img", {
                name: "Wallpaper mirror for Left display",
            }),
        ).toBe(canvas);
    });

    it("labels a presented preview without claiming animated desktop wallpaper", async () => {
        const draw = observeCanvasDrawing();
        const readSnapshot = vi.fn<ReadSnapshot>(async () => ({
            kind: "frame",
            frame: leftFrame,
        }));
        render(
            <HomeMirror
                outputs={outputs}
                readSnapshot={readSnapshot}
                state="preview-only"
            />,
        );
        await waitFor(() => expect(draw).toHaveBeenCalledWith("L", 0, 7, 8));
        expect(screen.getByRole("status").textContent).toContain(
            "Preview only",
        );
        expect(
            screen.getByText(
                "This is a preview, not animated desktop wallpaper.",
            ),
        ).toBeTruthy();
    });

    it.each([
        ["stopped", "Stopped", /start wallpaper to see/i],
        [
            "static-fallback",
            "Static fallback",
            /static wallpaper instead of live animation/i,
        ],
        ["unavailable", "Unavailable", /mirror is not available/i],
        ["disconnected", "Disconnected", /reconnect to the wallpaper service/i],
    ] as const)(
        "shows honest %s status without requesting a frame",
        (state, status, message) => {
            const readSnapshot = vi.fn<ReadSnapshot>(async () => ({
                kind: "not-presented",
            }));
            render(
                <HomeMirror
                    outputs={outputs}
                    readSnapshot={readSnapshot}
                    state={state}
                />,
            );
            expect(screen.getByRole("status").textContent).toContain(status);
            expect(screen.getByText(message)).toBeTruthy();
            expect(screen.queryByRole("img")).toBeNull();
            expect(readSnapshot).not.toHaveBeenCalled();
        },
    );

    it("explains when no outputs are available without requesting a frame", () => {
        const readSnapshot = vi.fn<ReadSnapshot>(async () => ({
            kind: "not-presented",
        }));
        render(
            <HomeMirror
                outputs={[]}
                readSnapshot={readSnapshot}
                state="live"
            />,
        );
        expect(
            screen.getByText("No wallpaper outputs are available."),
        ).toBeTruthy();
        expect(screen.queryByRole("radio")).toBeNull();
        expect(readSnapshot).not.toHaveBeenCalled();
    });
});
