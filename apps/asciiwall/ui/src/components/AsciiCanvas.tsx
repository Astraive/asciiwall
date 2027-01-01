import {
    useEffect,
    useEffectEvent,
    useRef,
    useState,
    useSyncExternalStore,
} from "react";
import { Button } from "./Primitives";
import styles from "./AsciiCanvas.module.css";

export type CellSnapshot = Readonly<{
    cols: number;
    rows: number;
    glyphs: string;
    fg: string;
    bg: string;
}>;

export type AsciiCanvasProps = {
    label: string;
    frame?: CellSnapshot | null;
    /** Requests or releases live frames; false includes hidden and motion-paused previews. */
    onVisibilityChange?: (active: boolean) => void;
    reducedMotion?: boolean;
    className?: string;
};

const cellWidth = 8;
const cellHeight = 14;
const invalidHex = /[^0-9a-f]/i;
const motionQuery = "(prefers-reduced-motion: reduce)";

function isCellSnapshot(frame: unknown): frame is CellSnapshot {
    if (typeof frame !== "object" || frame === null) return false;
    const { cols, rows, glyphs, fg, bg } = frame as Partial<CellSnapshot>;
    if (
        typeof cols !== "number" ||
        !Number.isInteger(cols) ||
        cols < 1 ||
        cols > 240 ||
        typeof rows !== "number" ||
        !Number.isInteger(rows) ||
        rows < 1 ||
        rows > 80 ||
        typeof glyphs !== "string" ||
        typeof fg !== "string" ||
        typeof bg !== "string"
    ) {
        return false;
    }

    const cells = cols * rows;
    if (
        glyphs.length < cells ||
        glyphs.length > cells * 2 ||
        fg.length !== cells * 6 ||
        bg.length !== fg.length ||
        invalidHex.test(fg) ||
        invalidHex.test(bg)
    ) {
        return false;
    }

    let count = 0;
    for (const glyph of glyphs) {
        if (++count > cells) return false;
        const code = glyph.charCodeAt(0);
        // Rust chars are Unicode scalar values, not lone UTF-16 surrogates.
        if (glyph.length === 1 && code >= 0xd800 && code <= 0xdfff)
            return false;
    }
    return count === cells;
}

function drawFrame(canvas: HTMLCanvasElement, frame: CellSnapshot) {
    const ctx = canvas.getContext("2d");
    if (!ctx) return false;
    const { cols, rows, glyphs, fg, bg } = frame;
    const width = cols * cellWidth;
    const height = rows * cellHeight;
    if (canvas.width !== width) canvas.width = width;
    if (canvas.height !== height) canvas.height = height;
    ctx.font = "12px 'JetBrains Mono', 'Cascadia Mono', monospace";
    ctx.textBaseline = "middle";
    ctx.textAlign = "left";

    let x = 0;
    let y = 0;
    let offset = 0;
    for (const glyph of glyphs) {
        const end = offset + 6;
        ctx.fillStyle = `#${bg.slice(offset, end)}`;
        ctx.fillRect(x, y, cellWidth, cellHeight);
        if (glyph !== " ") {
            ctx.fillStyle = `#${fg.slice(offset, end)}`;
            ctx.fillText(glyph, x, y + cellHeight / 2, cellWidth);
        }
        offset = end;
        x += cellWidth;
        if (x === width) {
            x = 0;
            y += cellHeight;
        }
    }
    return true;
}

function subscribeVisibility(update: () => void) {
    document.addEventListener("visibilitychange", update);
    return () => document.removeEventListener("visibilitychange", update);
}

function isDocumentVisible() {
    return document.visibilityState === "visible";
}

function subscribeMotion(update: () => void) {
    const query = window.matchMedia?.(motionQuery);
    query?.addEventListener("change", update);
    return () => query?.removeEventListener("change", update);
}

function prefersReducedMotion() {
    return window.matchMedia?.(motionQuery).matches ?? false;
}

function inactive() {
    return false;
}

export function AsciiCanvas({
    label,
    frame,
    onVisibilityChange,
    reducedMotion = false,
    className,
}: AsciiCanvasProps) {
    const canvasRef = useRef<HTMLCanvasElement>(null);
    const renderedFrame = useRef<CellSnapshot | null>(null);
    const lastDemand = useRef<boolean | undefined>(undefined);
    const [intersecting, setIntersecting] = useState(
        () => typeof IntersectionObserver === "undefined",
    );
    const [playing, setPlaying] = useState(false);
    const visible = useSyncExternalStore(
        subscribeVisibility,
        isDocumentVisible,
        inactive,
    );
    const systemReducedMotion = useSyncExternalStore(
        subscribeMotion,
        prefersReducedMotion,
        inactive,
    );
    const live = onVisibilityChange !== undefined;
    const motionLimited = reducedMotion || systemReducedMotion;
    const motionControl = live && motionLimited;
    const active =
        intersecting && visible && (!motionLimited || (live && playing));

    useEffect(() => {
        const canvas = canvasRef.current;
        if (!canvas || typeof IntersectionObserver === "undefined") return;
        const observer = new IntersectionObserver(([entry]) => {
            if (entry) setIntersecting(entry.isIntersecting);
        });
        observer.observe(canvas);
        return () => observer.disconnect();
    }, []);

    const reportDemand = useEffectEvent((demand: boolean) => {
        if (!onVisibilityChange || demand === lastDemand.current) return;
        lastDemand.current = demand;
        onVisibilityChange(demand);
        if (demand) {
            return () => {
                lastDemand.current = false;
                onVisibilityChange(false);
            };
        }
    });

    useEffect(() => {
        if (live) return reportDemand(active);
        lastDemand.current = undefined;
    }, [active, live]);

    useEffect(() => {
        const canvas = canvasRef.current;
        const previous = renderedFrame.current;
        // Always accept an initial still; leave its pixels intact while paused.
        if (!canvas || (!active && previous) || !frame || frame === previous) {
            return;
        }
        if (
            previous &&
            frame.cols === previous.cols &&
            frame.rows === previous.rows &&
            frame.glyphs === previous.glyphs &&
            frame.fg === previous.fg &&
            frame.bg === previous.bg
        ) {
            return;
        }
        if (isCellSnapshot(frame) && drawFrame(canvas, frame)) {
            renderedFrame.current = frame;
        }
    }, [active, frame]);

    return (
        <div className={`${styles.preview} ${className ?? ""}`}>
            <canvas
                ref={canvasRef}
                className={styles.canvas}
                role="img"
                aria-label={label}
            >
                {label}
            </canvas>
            {motionControl ? (
                <div className={styles.controls}>
                    <Button
                        size="sm"
                        onClick={() => setPlaying((value) => !value)}
                    >
                        {playing ? "Pause preview" : "Play preview"}
                    </Button>
                </div>
            ) : null}
        </div>
    );
}
