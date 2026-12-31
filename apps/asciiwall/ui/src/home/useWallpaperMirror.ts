import { useLayoutEffect, useRef, useState } from "react";
import type { CellSnapshot } from "../components/AsciiCanvas";

export type SnapshotRead =
    | { kind: "frame"; frame: CellSnapshot }
    | { kind: "not-presented" }
    | { kind: "rate-limited" }
    | { kind: "disconnected" };

export type ReadSnapshot = (displayId: string) => Promise<SnapshotRead>;

type MirrorSnapshot = { frame: CellSnapshot | null; stale: boolean };
const emptySnapshot: MirrorSnapshot = { frame: null, stale: false };
const pollInterval = 250;
const rateLimitCooldown = 1000;

export function useWallpaperMirror(
    read: ReadSnapshot,
    displayId: string,
    active: boolean,
): MirrorSnapshot {
    const [display, setDisplay] = useState(() => ({
        id: displayId,
        snapshot: emptySnapshot,
    }));
    const polling = useRef<{
        inFlight: boolean;
        nextStart: number;
        resume?: () => void;
    } | null>(null);

    // Drop the previous output before rendering, even when polling is paused.
    if (display.id !== displayId) {
        setDisplay({ id: displayId, snapshot: emptySnapshot });
    }

    // Invalidate old reads as soon as visibility or the selected output commits.
    useLayoutEffect(() => {
        if (!active) return;

        // A pending read and its cooldown outlive this visibility/display effect.
        const queue = (polling.current ??= { inFlight: false, nextStart: 0 });
        let obsolete = false;
        let timer: number | undefined;

        function schedule() {
            if (queue.inFlight) return;
            const delay = Math.max(
                0,
                Math.ceil(queue.nextStart - performance.now()),
            );
            timer = window.setTimeout(() => void poll(), delay);
        }

        async function poll() {
            queue.inFlight = true;
            let result: SnapshotRead;
            try {
                result = await read(displayId);
            } catch {
                result = { kind: "disconnected" };
            }
            const cooldown =
                result.kind === "rate-limited"
                    ? rateLimitCooldown
                    : pollInterval;
            queue.nextStart = performance.now() + cooldown;
            queue.inFlight = false;

            if (
                !obsolete &&
                (result.kind === "frame" || result.kind === "disconnected")
            ) {
                const incoming = result.kind === "frame" ? result.frame : null;
                setDisplay((current) => {
                    if (current.id !== displayId) return current;
                    const frame = incoming ?? current.snapshot.frame;
                    const stale = frame !== null && incoming === null;
                    if (
                        frame === current.snapshot.frame &&
                        stale === current.snapshot.stale
                    ) {
                        return current;
                    }
                    return { id: displayId, snapshot: { frame, stale } };
                });
            }
            queue.resume?.();
        }

        queue.resume = schedule;
        schedule();
        return () => {
            obsolete = true;
            queue.resume = undefined;
            window.clearTimeout(timer);
        };
    }, [active, displayId, read]);

    return display.id === displayId ? display.snapshot : emptySnapshot;
}
