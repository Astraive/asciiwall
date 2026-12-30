import {
    cleanup,
    fireEvent,
    render,
    screen,
    within,
} from "@testing-library/react";
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
    ColorField,
    GlyphPicker,
    NumberField,
    SearchField,
    Slider,
    TextField,
} from "./Fields";

afterEach(cleanup);

describe("numeric fields", () => {
    it("uses the ascii-ui slider shortcuts with bounds and a synchronized typed value", () => {
        function Example() {
            const [value, setValue] = useState(15);
            return (
                <Slider
                    label="Cell size"
                    value={value}
                    onChange={setValue}
                    min={10}
                    max={30}
                    defaultValue={15}
                    unit="px"
                    integer
                />
            );
        }

        render(<Example />);
        const slider = screen.getByRole<HTMLInputElement>("slider", {
            name: "Cell size",
            description: /10–30 px.*Default: 15 px/,
        });
        const typed = screen.getByRole<HTMLInputElement>("textbox", {
            name: "Cell size value",
        });

        for (const [key, value] of [
            ["ArrowRight", 16],
            ["ArrowUp", 17],
            ["ArrowDown", 16],
            ["ArrowLeft", 15],
            ["PageUp", 25],
            ["PageUp", 30],
            ["ArrowRight", 30],
            ["PageDown", 20],
            ["Home", 10],
            ["PageDown", 10],
            ["End", 30],
        ] as const) {
            expect(fireEvent.keyDown(slider, { key })).toBe(false);
            expect(slider.valueAsNumber).toBe(value);
            expect(typed.value).toBe(String(value));
            expect(slider.getAttribute("aria-valuetext")).toBe(`${value} px`);
        }

        fireEvent.change(typed, { target: { value: "22" } });
        expect(slider.valueAsNumber).toBe(30);
        fireEvent.keyDown(typed, { key: "Enter" });
        expect(slider.valueAsNumber).toBe(22);
        fireEvent.click(
            screen.getByRole("button", { name: "Reset Cell size to default" }),
        );
        expect(slider.valueAsNumber).toBe(15);
        expect(typed.value).toBe("15");
    });

    it("starts real steps at one hundredth of the range, even from an off-grid value", () => {
        const change = vi.fn();
        render(
            <Slider
                label="Intensity"
                value={2.345}
                onChange={change}
                min={0}
                max={5}
                defaultValue={2}
            />,
        );
        const slider = screen.getByRole<HTMLInputElement>("slider", {
            name: "Intensity",
        });
        expect(slider.valueAsNumber).toBe(2.345);
        fireEvent.keyDown(slider, { key: "ArrowUp" });
        expect(change.mock.lastCall?.[0]).toBeCloseTo(2.395);
        fireEvent.keyDown(slider, { key: "PageDown" });
        expect(change.mock.lastCall?.[0]).toBeCloseTo(1.845);
    });

    it("defers validation of incomplete text and rejects out-of-bounds commits", () => {
        function Example() {
            const [value, setValue] = useState(25);
            return (
                <NumberField
                    label="Speed"
                    value={value}
                    onChange={setValue}
                    min={-5}
                    max={50}
                    defaultValue={25}
                    unit="Hz"
                />
            );
        }

        render(<Example />);
        const field = screen.getByRole<HTMLInputElement>("textbox", {
            name: "Speed",
        });
        fireEvent.change(field, { target: { value: "-" } });
        expect(field.value).toBe("-");
        expect(screen.queryByRole("alert")).toBeNull();
        fireEvent.keyDown(field, { key: "Enter" });
        expect(screen.getByRole("alert").textContent).toBe(
            "Enter a finite number.",
        );
        expect(field.getAttribute("aria-invalid")).toBe("true");
        expect(
            screen.getByRole("textbox", {
                name: "Speed",
                description: /Enter a finite number/,
            }),
        ).toBe(field);

        for (const invalid of ["51", "-6"]) {
            fireEvent.change(field, { target: { value: invalid } });
            fireEvent.blur(field);
            expect(screen.getByRole("alert").textContent).toBe(
                "Enter a value from -5 to 50 Hz.",
            );
            expect(field.value).toBe(invalid);
            fireEvent.keyDown(field, { key: "Escape" });
            expect(field.value).toBe("25");
            expect(screen.queryByRole("alert")).toBeNull();
        }

        fireEvent.change(field, { target: { value: " -5.00 " } });
        fireEvent.blur(field);
        expect(field.value).toBe("-5");
        expect(field.getAttribute("aria-invalid")).toBeNull();
    });

    it("does not silently round fractional entries for integer fields", () => {
        const change = vi.fn();
        render(
            <NumberField
                label="Columns"
                value={80}
                onChange={change}
                min={40}
                max={120}
                defaultValue={80}
                integer
            />,
        );
        const field = screen.getByRole("textbox", { name: "Columns" });
        fireEvent.change(field, { target: { value: "80.5" } });
        fireEvent.keyDown(field, { key: "Enter" });
        expect(screen.getByRole("alert").textContent).toBe(
            "Enter a whole number.",
        );
        expect(change).not.toHaveBeenCalled();
    });
});

it("labels a plain text field and associates validation feedback with it", () => {
    const change = vi.fn();
    render(
        <TextField
            label="Preset name"
            description="Shown in the library."
            error="This name is taken."
            value="Outline"
            onChange={change}
        />,
    );
    const field = screen.getByRole("textbox", {
        name: "Preset name",
        description: "Shown in the library. This name is taken.",
    });
    expect(field.getAttribute("aria-invalid")).toBe("true");
    fireEvent.change(field, { target: { value: "Outline 2" } });
    expect(change).toHaveBeenCalledWith("Outline 2");
});

it("focuses and clears local search without intercepting / in editors", () => {
    function Example() {
        const [query, setQuery] = useState("dither");
        return (
            <>
                <SearchField
                    label="Find presets"
                    value={query}
                    onChange={setQuery}
                />
                <label>
                    Notes
                    <input />
                </label>
                <div contentEditable suppressContentEditableWarning>
                    <span>Editable preview</span>
                </div>
                <button type="button">Open library</button>
            </>
        );
    }

    render(<Example />);
    const search = screen.getByRole<HTMLInputElement>("searchbox", {
        name: "Find presets",
    });
    const notes = screen.getByRole("textbox", { name: "Notes" });
    const library = screen.getByRole("button", { name: "Open library" });
    notes.focus();
    expect(fireEvent.keyDown(notes, { key: "/" })).toBe(true);
    expect(fireEvent.keyDown(window, { key: "/" })).toBe(true);
    expect(document.activeElement).toBe(notes);
    library.focus();
    expect(
        fireEvent.keyDown(screen.getByText("Editable preview"), { key: "/" }),
    ).toBe(true);
    expect(document.activeElement).toBe(library);
    expect(fireEvent.keyDown(library, { key: "/", ctrlKey: true })).toBe(true);
    expect(fireEvent.keyDown(library, { key: "/" })).toBe(false);
    expect(document.activeElement).toBe(search);
    expect(fireEvent.keyDown(search, { key: "/" })).toBe(true);

    const clear = screen.getByRole("button", { name: "Clear Find presets" });
    clear.focus();
    fireEvent.click(clear);
    expect(search.value).toBe("");
    expect(document.activeElement).toBe(search);
    expect(
        screen.queryByRole("button", { name: "Clear Find presets" }),
    ).toBeNull();
});

it("keeps color swatch, hex text, validated presets, and contrast in sync", () => {
    function Example() {
        const [value, setValue] = useState("#000000");
        return (
            <ColorField
                label="Foreground"
                value={value}
                onChange={setValue}
                contrastAgainst="#fff"
                presets={[
                    { label: "Black", value: "#000" },
                    { label: "White", value: "#FFF" },
                    { label: "Broken", value: "not a color" },
                ]}
            />
        );
    }

    render(<Example />);
    const field = within(screen.getByRole("group", { name: "Foreground" }));
    const swatch = field.getByLabelText<HTMLInputElement>("Foreground swatch");
    const hex = field.getByRole<HTMLInputElement>("textbox", {
        name: "Foreground hex",
        description: "Contrast against #ffffff: 21.00:1",
    });
    expect(
        field.getByRole("button", { name: "Broken" }).hasAttribute("disabled"),
    ).toBe(true);
    expect(
        field.queryByRole("button", { name: "Black", pressed: true }),
    ).not.toBeNull();

    fireEvent.change(hex, { target: { value: "#F" } });
    expect(field.queryByRole("alert")).toBeNull();
    fireEvent.keyDown(hex, { key: "Enter" });
    expect(field.getByRole("alert").textContent).toContain("Enter a hex color");
    expect(swatch.value).toBe("#000000");

    fireEvent.change(hex, { target: { value: " #F80 " } });
    fireEvent.keyDown(hex, { key: "Enter" });
    expect(swatch.value).toBe("#ff8800");
    expect(hex.value).toBe("#ff8800");
    expect(field.queryByRole("alert")).toBeNull();
    expect(
        field.getByRole("textbox", {
            name: "Foreground hex",
            description: "Contrast against #ffffff: 2.39:1",
        }),
    ).toBe(hex);

    fireEvent.click(
        field.getByRole("button", { name: "White", pressed: false }),
    );
    expect(swatch.value).toBe("#ffffff");
    expect(
        field.getByRole("textbox", {
            name: "Foreground hex",
            description: "Contrast against #ffffff: 1.00:1",
        }),
    ).toBe(hex);
    fireEvent.change(swatch, { target: { value: "#000000" } });
    expect(hex.value).toBe("#000000");
    expect(
        field.queryByRole("button", { name: "Black", pressed: true }),
    ).not.toBeNull();
});

it("offers one named glyph repertoire selection with a density description per chip", () => {
    function Example() {
        const [value, setValue] = useState("fine");
        return (
            <GlyphPicker
                label="Repertoire"
                value={value}
                onChange={setValue}
                options={[
                    {
                        id: "fine",
                        label: "Fine",
                        glyphs: " .:-",
                        density: "Light density",
                    },
                    {
                        id: "bold",
                        label: "Bold",
                        glyphs: "▓█",
                        density: "Heavy density",
                    },
                ]}
            />
        );
    }

    render(<Example />);
    const picker = within(screen.getByRole("group", { name: "Repertoire" }));
    const fine = picker.getByRole<HTMLInputElement>("radio", {
        name: "Fine",
        description: "Light density",
        checked: true,
    });
    const bold = picker.getByRole<HTMLInputElement>("radio", {
        name: "Bold",
        description: "Heavy density",
        checked: false,
    });
    fireEvent.click(bold);
    expect(bold.checked).toBe(true);
    expect(fine.checked).toBe(false);
});
