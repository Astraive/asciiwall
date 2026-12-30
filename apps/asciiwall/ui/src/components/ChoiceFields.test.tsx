import {
    act,
    cleanup,
    createEvent,
    fireEvent,
    render,
    screen,
    within,
} from "@testing-library/react";
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
    Checkbox,
    Combobox,
    FilterBar,
    RadioGroup,
    SegmentedControl,
    Select,
    Switch,
    Tabs,
} from "./ChoiceFields";

const options = [
    { value: "amber", label: "Amber" },
    { value: "basalt", label: "Basalt", disabled: true },
    { value: "birch", label: "Birch" },
    { value: "blue", label: "Blue" },
];

function focus(element: HTMLElement) {
    act(() => element.focus());
}

function expectActiveOption(trigger: HTMLElement, label: string) {
    expect(trigger.getAttribute("aria-activedescendant")).toBe(
        screen.getByRole("option", { name: label }).id,
    );
}

function typeaheadKey(trigger: HTMLElement, key: string, timeStamp: number) {
    const event = createEvent.keyDown(trigger, { key });
    Object.defineProperty(event, "timeStamp", { value: timeStamp });
    fireEvent(trigger, event);
}

afterEach(cleanup);

describe("choice fields", () => {
    it.each([
        { Field: Switch, role: "switch" },
        { Field: Checkbox, role: "checkbox" },
    ])(
        "keeps $role changes controlled and honors a disabled field",
        ({ Field, role }) => {
            const onCheckedChange = vi.fn();
            const props = {
                label: "Enable animation",
                description: "Affects all displays.",
                onCheckedChange,
            };
            const { rerender } = render(<Field {...props} checked={false} />);
            const control = screen.getByRole(role, {
                name: props.label,
                description: props.description,
                checked: false,
            });
            fireEvent.click(control);
            expect(onCheckedChange).toHaveBeenCalledExactlyOnceWith(true);
            expect(screen.getByRole(role, { checked: false })).toBe(control);

            rerender(<Field {...props} checked disabled />);
            expect(screen.getByRole(role, { checked: true })).toBe(control);
            control.click();
            expect(onCheckedChange).toHaveBeenCalledTimes(1);
        },
    );

    it.each([
        { Field: RadioGroup, name: "RadioGroup" },
        { Field: SegmentedControl, name: "SegmentedControl" },
    ])(
        "names $name and keeps disabled choices out of the selection",
        ({ Field }) => {
            const onValueChange = vi.fn();
            const props = {
                label: "Palette",
                description: "Choose one palette for previews.",
                options,
                onValueChange,
            };
            const { rerender } = render(<Field {...props} value="basalt" />);
            const group = screen.getByRole("group", {
                name: props.label,
                description: props.description,
            });
            const basalt = within(group).getByRole("radio", { name: "Basalt" });
            const birch = within(group).getByRole("radio", { name: "Birch" });
            expect(
                within(group).queryByRole("radio", { checked: true }),
            ).toBeNull();
            basalt.click();
            expect(onValueChange).not.toHaveBeenCalled();

            focus(birch);
            expect(document.activeElement).toBe(birch);
            fireEvent.click(birch);
            expect(onValueChange).toHaveBeenCalledExactlyOnceWith("birch");
            expect(
                within(group).queryByRole("radio", { checked: true }),
            ).toBeNull();

            rerender(<Field {...props} value="blue" />);
            expect(within(group).getByRole("radio", { checked: true })).toBe(
                within(group).getByRole("radio", { name: "Blue" }),
            );
        },
    );

    it("changes only the requested filter and waits for the controlled value", () => {
        const onValueChange = vi.fn();
        const props = { label: "Filter by palette", options, onValueChange };
        const { rerender } = render(<FilterBar {...props} value={["amber"]} />);
        const filters = screen.getByRole("group", { name: props.label });
        const birch = within(filters).getByRole("button", {
            name: "Birch",
            pressed: false,
        });
        within(filters).getByRole("button", { name: "Basalt" }).click();
        expect(onValueChange).not.toHaveBeenCalled();
        fireEvent.click(birch);
        expect(onValueChange).toHaveBeenCalledExactlyOnceWith([
            "amber",
            "birch",
        ]);
        expect(birch.getAttribute("aria-pressed")).toBe("false");

        rerender(<FilterBar {...props} value={["amber", "birch"]} />);
        fireEvent.click(
            within(filters).getByRole("button", {
                name: "Amber",
                pressed: true,
            }),
        );
        expect(onValueChange).toHaveBeenLastCalledWith(["birch"]);
    });
});

describe("choice popovers", () => {
    it("typeaheads without committing, skips disabled options and accepts from the keyboard", () => {
        const onValueChange = vi.fn();
        const props = { label: "Palette", options, onValueChange };
        const { rerender } = render(<Select {...props} value="amber" />);
        const trigger = screen.getByRole("combobox", { name: props.label });
        focus(trigger);
        typeaheadKey(trigger, "b", 1000);
        expectActiveOption(trigger, "Birch");
        typeaheadKey(trigger, "l", 1100);
        expectActiveOption(trigger, "Blue");
        expect(screen.getByRole("option", { selected: true }).textContent).toBe(
            "Amber",
        );
        fireEvent.keyDown(trigger, { key: "Escape" });
        expect(screen.queryByRole("listbox")).toBeNull();
        expect(document.activeElement).toBe(trigger);
        expect(onValueChange).not.toHaveBeenCalled();

        fireEvent.keyDown(trigger, { key: "ArrowDown" });
        expectActiveOption(trigger, "Amber");
        fireEvent.keyDown(trigger, { key: "ArrowDown" });
        expectActiveOption(trigger, "Birch");
        screen.getByRole("option", { name: "Basalt" }).click();
        expect(onValueChange).not.toHaveBeenCalled();
        fireEvent.keyDown(trigger, { key: "Enter" });
        expect(onValueChange).toHaveBeenCalledExactlyOnceWith("birch");
        expect(screen.queryByRole("listbox")).toBeNull();
        expect(trigger.textContent).toBe("Amber");
        expect(document.activeElement).toBe(trigger);

        rerender(<Select {...props} value="birch" />);
        expect(trigger.textContent).toBe("Birch");
    });

    it("dismisses on Tab and an outside pointer without accepting or trapping focus", () => {
        const onValueChange = vi.fn();
        render(
            <>
                <Select
                    label="Palette"
                    value={null}
                    options={options}
                    onValueChange={onValueChange}
                />
                <button type="button">Apply</button>
            </>,
        );
        const trigger = screen.getByRole("combobox", { name: "Palette" });
        const outside = screen.getByRole("button", { name: "Apply" });
        focus(trigger);
        fireEvent.keyDown(trigger, { key: "End" });
        expectActiveOption(trigger, "Blue");
        expect(fireEvent.keyDown(trigger, { key: "Tab" })).toBe(true);
        expect(screen.queryByRole("listbox")).toBeNull();
        focus(outside);
        expect(document.activeElement).toBe(outside);

        focus(trigger);
        fireEvent.click(trigger);
        expect(screen.getByRole("listbox", { name: "Palette" })).toBeTruthy();
        fireEvent.pointerDown(outside);
        expect(screen.queryByRole("listbox")).toBeNull();
        expect(onValueChange).not.toHaveBeenCalled();
    });

    it("filters editable suggestions, restores the committed label on dismiss, and accepts a pointer selection", () => {
        const onValueChange = vi.fn();
        const props = { label: "Palette", options, onValueChange };
        const { rerender } = render(<Combobox {...props} value="amber" />);
        const input = screen.getByRole("combobox", { name: "Palette" });
        focus(input);
        fireEvent.change(input, { target: { value: "b" } });
        expectActiveOption(input, "Amber");
        fireEvent.keyDown(input, { key: "ArrowDown" });
        expectActiveOption(input, "Birch");
        expect(document.activeElement).toBe(input);
        fireEvent.change(input, { target: { value: "absent" } });
        expect(screen.getByRole("status").textContent).toBe(
            "No matching options",
        );
        expect(input.hasAttribute("aria-activedescendant")).toBe(false);
        fireEvent.keyDown(input, { key: "Enter" });
        expect(onValueChange).not.toHaveBeenCalled();
        fireEvent.keyDown(input, { key: "Escape" });
        expect((input as HTMLInputElement).value).toBe("Amber");
        expect(document.activeElement).toBe(input);

        fireEvent.change(input, { target: { value: "lu" } });
        const option = screen.getByRole("option", { name: "Blue" });
        expect(screen.getAllByRole("option")).toEqual([option]);
        fireEvent.mouseDown(option);
        fireEvent.click(option);
        expect(onValueChange).toHaveBeenCalledExactlyOnceWith("blue");
        expect(screen.queryByRole("listbox")).toBeNull();
        expect(document.activeElement).toBe(input);
        rerender(<Combobox {...props} value="blue" />);
        expect((input as HTMLInputElement).value).toBe("Blue");
    });
});

function InstalledLibrary() {
    const [filters, setFilters] = useState<string[]>([]);
    return (
        <FilterBar
            label="Filter installed wallpapers"
            options={options}
            value={filters}
            onValueChange={setFilters}
        >
            <label>
                Search library
                <input type="search" />
            </label>
        </FilterBar>
    );
}

describe("Library subsection tabs", () => {
    const libraryTabs = [
        {
            value: "installed",
            label: "Installed",
            panel: <InstalledLibrary />,
        },
        {
            value: "online",
            label: "Online catalog",
            disabled: true,
            panel: "Download wallpapers",
        },
        {
            value: "import",
            label: "Import",
            panel: <button type="button">Choose .asciiwall file…</button>,
        },
    ];

    it("keeps one tab stop, wraps arrows past disabled tabs, and keeps the panel until activation", () => {
        function Library() {
            const [section, setSection] = useState("installed");
            return (
                <Tabs
                    label="Library"
                    options={libraryTabs}
                    value={section}
                    onValueChange={setSection}
                />
            );
        }

        render(<Library />);
        const tabs = screen.getByRole("tablist", { name: "Library" });
        const installed = within(tabs).getByRole("tab", { name: "Installed" });
        const catalog = within(tabs).getByRole("tab", {
            name: "Online catalog",
        });
        const importTab = within(tabs).getByRole("tab", { name: "Import" });
        const installedPanel = screen.getByRole("tabpanel", {
            name: "Installed",
        });
        expect(installed.tabIndex).toBe(0);
        expect(catalog.tabIndex).toBe(-1);
        expect(importTab.tabIndex).toBe(-1);
        expect(installedPanel.tabIndex).toBe(0);
        expect(
            within(installedPanel).getByRole("searchbox", {
                name: "Search library",
            }).tabIndex,
        ).toBe(0);
        expect(
            screen.queryByRole("button", { name: "Choose .asciiwall file…" }),
        ).toBeNull();

        focus(installed);
        fireEvent.keyDown(installed, { key: "ArrowRight" });
        expect(document.activeElement).toBe(importTab);
        expect(importTab.tabIndex).toBe(0);
        expect(installed.tabIndex).toBe(-1);
        expect(installed.getAttribute("aria-selected")).toBe("true");
        fireEvent.keyDown(importTab, { key: "ArrowRight" });
        expect(document.activeElement).toBe(installed);
        fireEvent.keyDown(installed, { key: "End" });
        expect(document.activeElement).toBe(importTab);
        fireEvent.keyDown(importTab, { key: "Home" });
        expect(document.activeElement).toBe(installed);
        fireEvent.keyDown(installed, { key: "ArrowLeft" });
        expect(document.activeElement).toBe(importTab);
        expect(fireEvent.keyDown(importTab, { key: "Tab" })).toBe(true);
        focus(installedPanel);
        expect(installed.tabIndex).toBe(0);

        focus(importTab);
        expect(fireEvent.keyDown(importTab, { key: "Enter" })).toBe(true);
        expect(fireEvent.keyDown(importTab, { key: " " })).toBe(true);
        // jsdom does not synthesize a native button click from key events.
        fireEvent.click(importTab);
        expect(
            screen.queryByRole("tabpanel", { name: "Installed" }),
        ).toBeNull();
        const importPanel = screen.getByRole("tabpanel", { name: "Import" });
        expect(importTab.getAttribute("aria-controls")).toBe(importPanel.id);
        expect(
            within(importPanel).getByRole("button", {
                name: "Choose .asciiwall file…",
            }),
        ).toBeTruthy();
        expect(
            screen.queryByRole("searchbox", { name: "Search library" }),
        ).toBeNull();
    });

    it("keeps a reachable panel when the controlled option is disabled or removed", () => {
        const onValueChange = vi.fn();
        const props = { label: "Library", options: libraryTabs, onValueChange };
        const { rerender } = render(<Tabs {...props} value="online" />);
        expect(
            screen.getByRole("tab", { name: "Installed", selected: true })
                .tabIndex,
        ).toBe(0);
        expect(
            screen.getByRole("tabpanel", { name: "Installed" }).tabIndex,
        ).toBe(0);
        screen.getByRole("tab", { name: "Online catalog" }).click();
        expect(onValueChange).not.toHaveBeenCalled();

        rerender(<Tabs {...props} value="import" />);
        expect(
            screen.getByRole("tab", { name: "Import", selected: true })
                .tabIndex,
        ).toBe(0);
        rerender(
            <Tabs
                {...props}
                options={libraryTabs.slice(0, 2)}
                value="import"
            />,
        );
        expect(
            screen.getByRole("tab", { name: "Installed", selected: true })
                .tabIndex,
        ).toBe(0);
        expect(screen.queryByRole("tabpanel", { name: "Import" })).toBeNull();
    });
});
