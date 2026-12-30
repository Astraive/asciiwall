import {
    act,
    cleanup,
    fireEvent,
    render,
    screen,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AsciiCanvas, type CellSnapshot } from "./AsciiCanvas";

const frame: CellSnapshot = {
    cols: 2,
    rows: 2,
    glyphs: "A😀z ",
    fg: "123456ABCDEF102030010101",
    bg: "0102030405060708090A0B0C",
};
const nextFrame = { ...frame, glyphs: "BEAR" };
const label = "A forest rendered as ASCII";
let visibility: DocumentVisibilityState;

function solidFrame(cols: number, rows: number): CellSnapshot {
    const size = cols * rows;
    return {
        cols,
        rows,
        glyphs: "A".repeat(size),
        fg: "abcdef".repeat(size),
        bg: "000000".repeat(size),
    };
}

function mockDrawing() {
    const draw = vi.fn();
    const context = {
        fillStyle: "",
        fillRect(x: number, y: number, width: number, height: number) {
            draw("rect", this.fillStyle, x, y, width, height);
        },
        fillText(glyph: string, x: number, y: number, maxWidth: number) {
            draw("text", this.fillStyle, glyph, x, y, maxWidth);
        },
    };
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(
        context as unknown as CanvasRenderingContext2D,
    );
    return draw;
}

function mockIntersection() {
    let notify: IntersectionObserverCallback | undefined;
    class Observer {
        observe = vi.fn();
        disconnect = vi.fn();

        constructor(callback: IntersectionObserverCallback) {
            notify = callback;
        }
    }
    vi.stubGlobal("IntersectionObserver", Observer);
    return (isIntersecting: boolean) => {
        act(() => {
            notify?.(
                [{ isIntersecting } as IntersectionObserverEntry],
                {} as IntersectionObserver,
            );
        });
    };
}

beforeEach(() => {
    vi.stubGlobal("IntersectionObserver", undefined);
    visibility = "visible";
    vi.spyOn(document, "visibilityState", "get").mockImplementation(
        () => visibility,
    );
});

afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
});

describe("AsciiCanvas", () => {
    it("draws row-major color pairs and treats a supplementary glyph as one cell", () => {
        const draw = mockDrawing();
        const { rerender } = render(
            <AsciiCanvas label={label} frame={frame} />,
        );

        expect(screen.getByRole("img", { name: label })).toBeInstanceOf(
            HTMLCanvasElement,
        );
        expect(draw.mock.calls).toEqual([
            ["rect", "#010203", 0, 0, 8, 14],
            ["text", "#123456", "A", 0, 7, 8],
            ["rect", "#040506", 8, 0, 8, 14],
            ["text", "#ABCDEF", "😀", 8, 7, 8],
            ["rect", "#070809", 0, 14, 8, 14],
            ["text", "#102030", "z", 0, 21, 8],
            ["rect", "#0A0B0C", 8, 14, 8, 14],
        ]);
        draw.mockClear();
        rerender(<AsciiCanvas label={label} frame={{ ...frame }} />);
        expect(draw).not.toHaveBeenCalled();
    });

    const invalidFields: [string, Partial<CellSnapshot>][] = [
        ["out-of-bounds width", solidFrame(241, 1)],
        ["out-of-bounds height", solidFrame(1, 81)],
        ["fractional dimension", solidFrame(2.5, 2)],
        ["wrong Unicode cell count", { glyphs: "AB😀😀C" }],
        ["lone surrogate", { glyphs: "ABC\ud800" }],
        ["short color data", { fg: "000000" }],
        ["non-hex color data", { bg: `${frame.bg.slice(0, -1)}\n` }],
    ];
    it.each(invalidFields)(
        "keeps the previous still for %s",
        (_reason, invalid) => {
            const draw = mockDrawing();
            const { rerender } = render(
                <AsciiCanvas label={label} frame={frame} />,
            );
            const canvas = screen.getByRole<HTMLCanvasElement>("img", {
                name: label,
            });
            const { width, height } = canvas;
            draw.mockClear();

            rerender(
                <AsciiCanvas label={label} frame={{ ...frame, ...invalid }} />,
            );

            expect(draw).not.toHaveBeenCalled();
            expect(canvas.width).toBe(width);
            expect(canvas.height).toBe(height);
        },
    );

    it("pauses demand offscreen or in a hidden document and holds the still until visible", () => {
        const draw = mockDrawing();
        const intersect = mockIntersection();
        const demand = vi.fn();
        const { rerender, unmount } = render(
            <AsciiCanvas
                label={label}
                frame={frame}
                onVisibilityChange={demand}
            />,
        );
        expect(demand.mock.calls).toEqual([[false]]);
        intersect(true);
        expect(demand.mock.calls).toEqual([[false], [true]]);

        draw.mockClear();
        visibility = "hidden";
        fireEvent(document, new Event("visibilitychange"));
        expect(demand.mock.calls).toEqual([[false], [true], [false]]);
        rerender(
            <AsciiCanvas
                label={label}
                frame={nextFrame}
                onVisibilityChange={demand}
            />,
        );
        expect(draw).not.toHaveBeenCalled();

        intersect(false);
        visibility = "visible";
        fireEvent(document, new Event("visibilitychange"));
        expect(demand.mock.calls).toEqual([[false], [true], [false]]);
        expect(draw).not.toHaveBeenCalled();

        intersect(true);
        expect(demand).toHaveBeenLastCalledWith(true);
        expect(draw).toHaveBeenCalledWith("text", "#123456", "B", 0, 7, 8);
        unmount();
        expect(demand.mock.calls).toEqual([
            [false],
            [true],
            [false],
            [true],
            [false],
        ]);
    });

    it("requires Play before taking live frames under reduced motion", () => {
        const draw = mockDrawing();
        vi.stubGlobal(
            "matchMedia",
            vi.fn(() => ({
                matches: true,
                addEventListener: vi.fn(),
                removeEventListener: vi.fn(),
            })),
        );
        const demand = vi.fn();
        const { rerender } = render(
            <AsciiCanvas
                label={label}
                frame={frame}
                onVisibilityChange={demand}
            />,
        );
        expect(demand.mock.calls).toEqual([[false]]);
        draw.mockClear();
        rerender(
            <AsciiCanvas
                label={label}
                frame={nextFrame}
                onVisibilityChange={demand}
            />,
        );
        expect(draw).not.toHaveBeenCalled();

        fireEvent.click(screen.getByRole("button", { name: "Play preview" }));
        expect(demand).toHaveBeenLastCalledWith(true);
        expect(draw).toHaveBeenCalledWith("text", "#123456", "B", 0, 7, 8);
        fireEvent.click(screen.getByRole("button", { name: "Pause preview" }));
        expect(demand.mock.calls).toEqual([[false], [true], [false]]);
    });
});
