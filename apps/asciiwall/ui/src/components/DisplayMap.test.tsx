import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { afterEach, describe, expect, it } from "vitest";
import { DisplayMap, type Display } from "./DisplayMap";

const displays: Display[] = [
    {
        id: "a",
        label: "Main",
        status: "Live",
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    },
    {
        id: "b",
        label: "Portrait",
        status: "Paused",
        x: -1080,
        y: -400,
        width: 1080,
        height: 1920,
    },
];

function ConnectedMap() {
    const [value, setValue] = useState("a");
    return (
        <DisplayMap
            label="Wallpaper outputs"
            displays={displays}
            value={value}
            onChange={setValue}
        />
    );
}

afterEach(cleanup);

describe("display map", () => {
    it("selects and focuses the next output with arrows without adding a second tab stop", () => {
        render(<ConnectedMap />);
        const main = screen.getByRole("radio", { name: "Main, Live" });
        const portrait = screen.getByRole("radio", {
            name: "Portrait, Paused",
        });
        main.focus();
        fireEvent.keyDown(main, { key: "ArrowRight" });
        expect(document.activeElement).toBe(portrait);
        expect(portrait.getAttribute("aria-checked")).toBe("true");
        expect(main.getAttribute("tabindex")).toBe("-1");
        fireEvent.keyDown(portrait, { key: "Home" });
        expect(document.activeElement).toBe(main);
        expect(main.getAttribute("aria-checked")).toBe("true");
    });
});
