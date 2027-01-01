import {
    cleanup,
    fireEvent,
    render,
    screen,
    within,
} from "@testing-library/react";
import { useRef, useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
    ConfirmDialog,
    Dialog,
    ProgressBar,
    Sheet,
    Stepper,
    Toast,
} from "./Feedback";

const dialogPrototype = HTMLDialogElement.prototype;
const nativeShowModal = Object.getOwnPropertyDescriptor(
    dialogPrototype,
    "showModal",
);
const nativeClose = Object.getOwnPropertyDescriptor(dialogPrototype, "close");

afterEach(cleanup);

describe("modal feedback", () => {
    beforeEach(() => {
        // jsdom does not provide top-layer modal behavior. Edge covers native
        // tab containment; this shim only exposes the open/closed DOM state.
        Object.defineProperties(dialogPrototype, {
            showModal: {
                configurable: true,
                value(this: HTMLDialogElement) {
                    this.open = true;
                },
            },
            close: {
                configurable: true,
                value(this: HTMLDialogElement) {
                    this.open = false;
                },
            },
        });
    });

    afterEach(() => {
        cleanup();
        for (const [key, descriptor] of [
            ["showModal", nativeShowModal],
            ["close", nativeClose],
        ] as const) {
            if (descriptor)
                Object.defineProperty(dialogPrototype, key, descriptor);
            else Reflect.deleteProperty(dialogPrototype, key);
        }
    });

    it.each([
        { component: Dialog, kind: "Dialog" },
        { component: Sheet, kind: "Sheet" },
    ])(
        "$kind requests dismissal on Escape and restores focus only after its owner closes it",
        ({ component: Modal }) => {
            const onClose = vi.fn();

            function Fixture({ open }: { open: boolean }) {
                const nameRef = useRef<HTMLInputElement>(null);

                return (
                    <>
                        <button type="button">Edit scene</button>
                        <Modal
                            open={open}
                            onClose={onClose}
                            title="Scene details"
                            initialFocusRef={nameRef}
                        >
                            <label>
                                Scene name <input ref={nameRef} />
                            </label>
                        </Modal>
                    </>
                );
            }

            const { rerender } = render(<Fixture open={false} />);
            const opener = screen.getByRole("button", { name: "Edit scene" });
            opener.focus();
            rerender(<Fixture open />);

            const modal = screen.getByRole("dialog", { name: "Scene details" });
            const name = within(modal).getByRole("textbox", {
                name: "Scene name",
            });
            expect(document.activeElement).toBe(name);

            // This is the cancel event the browser dispatches for Escape.
            expect(
                fireEvent(modal, new Event("cancel", { cancelable: true })),
            ).toBe(false);
            expect(onClose).toHaveBeenCalledTimes(1);
            expect(modal.hasAttribute("open")).toBe(true);
            expect(document.activeElement).toBe(name);

            rerender(<Fixture open={false} />);
            expect(modal.hasAttribute("open")).toBe(false);
            expect(screen.queryByRole("dialog")).toBeNull();
            expect(document.activeElement).toBe(opener);
        },
    );

    it("restores focus when an open dialog unmounts", () => {
        render(<button type="button">Edit scene</button>);
        const opener = screen.getByRole("button", { name: "Edit scene" });
        opener.focus();

        const { unmount } = render(
            <Dialog open onClose={vi.fn()} title="Scene details" />,
        );
        const close = screen.getByRole("button", { name: "Close" });
        close.focus();
        expect(document.activeElement).toBe(close);

        unmount();
        expect(document.activeElement).toBe(opener);
    });

    it("starts destructive confirmation on Cancel and leaves the destructive action untouched when canceled", () => {
        const onConfirm = vi.fn();

        function Fixture() {
            const [open, setOpen] = useState(false);

            return (
                <>
                    <button type="button" onClick={() => setOpen(true)}>
                        Remove scene
                    </button>
                    <ConfirmDialog
                        open={open}
                        onClose={() => setOpen(false)}
                        title="Remove Rain?"
                        description="This removes Rain from every playlist."
                        confirmLabel="Remove Rain"
                        onConfirm={onConfirm}
                        variant="danger"
                    />
                </>
            );
        }

        render(<Fixture />);
        const opener = screen.getByRole("button", { name: "Remove scene" });
        opener.focus();
        fireEvent.click(opener);

        const confirmation = screen.getByRole("alertdialog", {
            name: "Remove Rain?",
            description: "This removes Rain from every playlist.",
        });
        const cancel = within(confirmation).getByRole("button", {
            name: "Cancel",
        });
        expect(document.activeElement).toBe(cancel);
        fireEvent.click(cancel);
        expect(screen.queryByRole("alertdialog")).toBeNull();
        expect(onConfirm).not.toHaveBeenCalled();
        expect(document.activeElement).toBe(opener);
    });
});

it("announces toast updates in the existing status region without stealing focus", () => {
    const onUndo = vi.fn();
    const { rerender } = render(
        <>
            <button type="button">Save settings</button>
            <Toast />
        </>,
    );
    const save = screen.getByRole("button", { name: "Save settings" });
    const region = screen.getByRole("status", { name: "Notifications" });
    save.focus();

    rerender(
        <>
            <button type="button">Save settings</button>
            <Toast
                message="Settings saved"
                action={{ label: "Undo", onClick: onUndo }}
            />
        </>,
    );

    expect(screen.getByRole("status", { name: "Notifications" })).toBe(region);
    expect(region.textContent).toBe("Settings saved");
    expect(document.activeElement).toBe(save);
    fireEvent.click(screen.getByRole("button", { name: "Undo" }));
    expect(onUndo).toHaveBeenCalledTimes(1);
});

it("does not report progress as zero while measurement is unavailable", () => {
    const { rerender } = render(<ProgressBar label="Downloading pack" />);
    const progress = screen.getByRole("progressbar", {
        name: "Downloading pack",
    });
    expect(progress.hasAttribute("value")).toBe(false);

    rerender(<ProgressBar label="Downloading pack" value={512} max={2048} />);
    expect(progress.getAttribute("value")).toBe("512");
    expect(progress.getAttribute("max")).toBe("2048");
});

it("moves the current-step marker when the active phase changes", () => {
    const steps = ["Download", "Verify", "Install"];
    const { rerender } = render(
        <Stepper label="Install pack" steps={steps} currentStep={1} />,
    );
    const list = screen.getByRole("list", { name: "Install pack" });
    rerender(<Stepper label="Install pack" steps={steps} currentStep={2} />);
    const items = within(list).getAllByRole("listitem");
    expect(items.filter((step) => step.hasAttribute("aria-current"))).toEqual([
        within(list).getByText("Verify"),
    ]);
    expect(screen.getByText("Step 2 of 3")).toBeTruthy();
});
