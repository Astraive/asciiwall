import { act, cleanup, renderHook } from "@testing-library/react";
import { StrictMode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CellSnapshot } from "../components/AsciiCanvas";
import {
    useWallpaperMirror,
    type ReadSnapshot,
    type SnapshotRead,
} from "./useWallpaperMirror";

const firstFrame: CellSnapshot = {
    cols: 1,
    rows: 1,
    glyphs: "A",
    fg: "ffffff",
    bg: "000000",
};
const nextFrame: CellSnapshot = { ...firstFrame, glyphs: "B" };
const firstRead: SnapshotRead = { kind: "frame", frame: firstFrame };
const nextRead: SnapshotRead = { kind: "frame", frame: nextFrame };
const empty = { frame: null, stale: false };

function pendingRead() {
    let resolve!: (result: SnapshotRead) => void;
    const promise = new Promise<SnapshotRead>((finish) => {
        resolve = finish;
    });
    return { promise, resolve };
}

async function advance(ms: number) {
    await act(async () => {
        await vi.advanceTimersByTimeAsync(ms);
    });
}

beforeEach(() => {
    vi.useFakeTimers({ toFake: ["performance", "setTimeout", "clearTimeout"] });
});

afterEach(() => {
    cleanup();
    vi.useRealTimers();
});

describe("useWallpaperMirror", () => {
    it("pauses when hidden or offscreen and keeps the still until reopening", async () => {
        const read = vi
            .fn<ReadSnapshot>()
            .mockResolvedValue(nextRead)
            .mockResolvedValueOnce(firstRead);
        const { result, rerender, unmount } = renderHook(
            ({ visible, onscreen }) =>
                useWallpaperMirror(read, "main", visible && onscreen),
            {
                initialProps: { visible: false, onscreen: true },
                wrapper: StrictMode,
            },
        );

        await advance(1000);
        expect(read).not.toHaveBeenCalled();
        expect(result.current).toEqual(empty);

        rerender({ visible: true, onscreen: true });
        await advance(0);
        expect(read).toHaveBeenCalledExactlyOnceWith("main");
        expect(result.current).toEqual({ frame: firstFrame, stale: false });

        rerender({ visible: true, onscreen: false });
        await advance(1000);
        rerender({ visible: false, onscreen: true });
        await advance(1000);
        expect(read).toHaveBeenCalledTimes(1);
        expect(result.current).toEqual({ frame: firstFrame, stale: false });

        rerender({ visible: true, onscreen: true });
        await advance(0);
        expect(read).toHaveBeenCalledTimes(2);
        expect(result.current).toEqual({ frame: nextFrame, stale: false });
        unmount();
        await advance(1000);
        expect(read).toHaveBeenCalledTimes(2);
    });

    it("does not publish or overlap a read from before a hide and reopen", async () => {
        const pending = pendingRead();
        const read = vi
            .fn<ReadSnapshot>()
            .mockResolvedValue(nextRead)
            .mockReturnValueOnce(pending.promise);
        const { result, rerender } = renderHook(
            ({ active }) => useWallpaperMirror(read, "main", active),
            { initialProps: { active: true } },
        );

        await advance(0);
        expect(read).toHaveBeenCalledTimes(1);
        rerender({ active: false });
        await advance(1000);
        rerender({ active: true });
        await advance(1000);
        expect(read).toHaveBeenCalledTimes(1);

        await act(async () => pending.resolve(firstRead));
        expect(result.current).toEqual(empty);
        await advance(249);
        expect(read).toHaveBeenCalledTimes(1);
        await advance(1);
        expect(read).toHaveBeenCalledTimes(2);
        expect(result.current).toEqual({ frame: nextFrame, stale: false });
    });

    it("drops the old display frame immediately and ignores its in-flight response", async () => {
        const pending = pendingRead();
        const read = vi
            .fn<ReadSnapshot>()
            .mockResolvedValue(nextRead)
            .mockResolvedValueOnce(firstRead)
            .mockReturnValueOnce(pending.promise);
        const { result, rerender } = renderHook(
            ({ displayId }) => useWallpaperMirror(read, displayId, true),
            { initialProps: { displayId: "main" } },
        );

        await advance(250);
        expect(read.mock.calls).toEqual([["main"], ["main"]]);
        expect(result.current).toEqual({ frame: firstFrame, stale: false });

        rerender({ displayId: "portrait" });
        expect(result.current).toEqual(empty);
        await advance(1000);
        expect(read).toHaveBeenCalledTimes(2);
        rerender({ displayId: "main" });
        expect(result.current).toEqual(empty);
        await act(async () => pending.resolve(firstRead));
        expect(result.current).toEqual(empty);

        rerender({ displayId: "portrait" });
        await advance(249);
        expect(read).toHaveBeenCalledTimes(2);
        await advance(1);
        expect(read.mock.calls).toEqual([["main"], ["main"], ["portrait"]]);
        expect(result.current).toEqual({ frame: nextFrame, stale: false });
    });

    it("starts at most four reads in any rolling second", async () => {
        const starts: number[] = [];
        const read: ReadSnapshot = async () => {
            starts.push(performance.now());
            return firstRead;
        };
        renderHook(() => useWallpaperMirror(read, "main", true));

        await advance(1999);
        expect(starts).toEqual([0, 250, 500, 750, 1000, 1250, 1500, 1750]);
    });

    it("honors each rate-limit cooldown without changing the retained frame", async () => {
        const limited: SnapshotRead = { kind: "rate-limited" };
        const read = vi
            .fn<ReadSnapshot>()
            .mockResolvedValue(nextRead)
            .mockResolvedValueOnce(firstRead)
            .mockResolvedValueOnce(limited)
            .mockResolvedValueOnce(limited);
        const { result, rerender } = renderHook(
            ({ active }) => useWallpaperMirror(read, "main", active),
            { initialProps: { active: true } },
        );

        await advance(250);
        expect(read).toHaveBeenCalledTimes(2);
        expect(result.current).toEqual({ frame: firstFrame, stale: false });

        rerender({ active: false });
        await advance(500);
        rerender({ active: true });
        await advance(499);
        expect(read).toHaveBeenCalledTimes(2);
        await advance(1);
        expect(read).toHaveBeenCalledTimes(3);
        expect(result.current).toEqual({ frame: firstFrame, stale: false });

        await advance(999);
        expect(read).toHaveBeenCalledTimes(3);
        await advance(1);
        expect(read).toHaveBeenCalledTimes(4);
        expect(result.current).toEqual({ frame: nextFrame, stale: false });
    });

    it("retains a same-display frame as stale after disconnect until a fresh frame arrives", async () => {
        const disconnected: SnapshotRead = { kind: "disconnected" };
        const read = vi
            .fn<ReadSnapshot>()
            .mockResolvedValue(nextRead)
            .mockResolvedValueOnce(disconnected)
            .mockResolvedValueOnce(firstRead)
            .mockResolvedValueOnce(disconnected)
            .mockResolvedValueOnce({ kind: "not-presented" });
        const { result } = renderHook(() =>
            useWallpaperMirror(read, "main", true),
        );

        await advance(0);
        expect(result.current).toEqual(empty);
        await advance(250);
        expect(result.current).toEqual({ frame: firstFrame, stale: false });
        await advance(250);
        expect(result.current).toEqual({ frame: firstFrame, stale: true });
        await advance(250);
        expect(result.current).toEqual({ frame: firstFrame, stale: true });
        await advance(250);
        expect(result.current).toEqual({ frame: nextFrame, stale: false });
    });

    it("recovers polling after a rejected transport read", async () => {
        const read = vi
            .fn<ReadSnapshot>()
            .mockResolvedValue(nextRead)
            .mockResolvedValueOnce(firstRead)
            .mockRejectedValueOnce(new Error("Connection closed"));
        const { result } = renderHook(() =>
            useWallpaperMirror(read, "main", true),
        );

        await advance(250);
        expect(result.current).toEqual({ frame: firstFrame, stale: true });
        await advance(250);
        expect(result.current).toEqual({ frame: nextFrame, stale: false });
    });
});
