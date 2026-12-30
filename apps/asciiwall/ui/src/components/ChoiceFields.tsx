import { useEffect, useId, useRef, useState } from "react";
import type { KeyboardEvent, ReactNode } from "react";
import styles from "./ChoiceFields.module.css";

export interface ChoiceOption {
    value: string;
    label: string;
    disabled?: boolean;
}

interface NamedField {
    label: string;
    description?: string;
}

export interface ToggleFieldProps extends NamedField {
    checked: boolean;
    onCheckedChange: (checked: boolean) => void;
    disabled?: boolean;
    name?: string;
}

function ToggleField({
    kind,
    label,
    description,
    checked,
    onCheckedChange,
    disabled,
    name,
}: ToggleFieldProps & { kind: "switch" | "checkbox" }) {
    const id = useId();
    return (
        <div className={styles.field}>
            <label className={styles.toggle}>
                <input
                    type="checkbox"
                    role={kind === "switch" ? "switch" : undefined}
                    className={styles[kind]}
                    checked={checked}
                    disabled={disabled}
                    name={name}
                    aria-describedby={description ? id : undefined}
                    onChange={(event) =>
                        onCheckedChange(event.currentTarget.checked)
                    }
                />
                <span>{label}</span>
            </label>
            {description && (
                <p id={id} className={styles.description}>
                    {description}
                </p>
            )}
        </div>
    );
}

export function Switch(props: ToggleFieldProps) {
    return <ToggleField kind="switch" {...props} />;
}

export function Checkbox(props: ToggleFieldProps) {
    return <ToggleField kind="checkbox" {...props} />;
}

interface SingleChoiceProps extends NamedField {
    options: readonly ChoiceOption[];
    value: string | null;
    onValueChange: (value: string) => void;
    disabled?: boolean;
}

export interface RadioGroupProps extends SingleChoiceProps {
    name?: string;
}

function RadioChoices({
    kind,
    label,
    description,
    options,
    value,
    onValueChange,
    disabled,
    name,
}: RadioGroupProps & { kind: "radios" | "segments" }) {
    const id = useId();
    const descriptionId = `${id}-description`;
    return (
        <fieldset
            className={styles.group}
            disabled={disabled}
            aria-describedby={description ? descriptionId : undefined}
        >
            <legend className={styles.label}>{label}</legend>
            {description && (
                <p id={descriptionId} className={styles.groupDescription}>
                    {description}
                </p>
            )}
            <div className={styles[kind]}>
                {options.map((option) => (
                    <label key={option.value} className={styles.radioChoice}>
                        <input
                            type="radio"
                            name={name ?? id}
                            value={option.value}
                            checked={!option.disabled && option.value === value}
                            disabled={option.disabled}
                            onChange={() => onValueChange(option.value)}
                        />
                        <span>{option.label}</span>
                    </label>
                ))}
            </div>
        </fieldset>
    );
}

export function RadioGroup(props: RadioGroupProps) {
    return <RadioChoices kind="radios" {...props} />;
}

export function SegmentedControl(props: RadioGroupProps) {
    return <RadioChoices kind="segments" {...props} />;
}

export interface ChoicePopupProps extends SingleChoiceProps {
    placeholder?: string;
}

interface PopupState {
    query: string | null;
    activeValue: string | null;
}

const TYPEAHEAD_TIMEOUT_MS = 500;

function nextEnabledIndex(
    options: readonly ChoiceOption[],
    start: number,
    direction: 1 | -1,
    matches?: (option: ChoiceOption) => boolean,
) {
    for (let step = 1; step <= options.length; step++) {
        const index =
            (start + step * direction + options.length) % options.length;
        const option = options[index];
        if (option && !option.disabled && (!matches || matches(option))) {
            return index;
        }
    }
    return -1;
}

function ChoicePopup({
    kind,
    label,
    description,
    options,
    value,
    onValueChange,
    disabled,
    placeholder = "Choose an option",
}: ChoicePopupProps & { kind: "select" | "combobox" }) {
    const id = useId();
    const labelId = `${id}-label`;
    const descriptionId = `${id}-description`;
    const listId = `${id}-list`;
    const root = useRef<HTMLDivElement>(null);
    const typeahead = useRef({ prefix: "", time: 0 });
    const [popup, setPopup] = useState<PopupState | null>(null);
    if (disabled && popup) {
        setPopup(null);
    }
    const expanded = !disabled && popup !== null;
    const selectedIndex = options.findIndex(
        (option) => !option.disabled && option.value === value,
    );
    const selectedLabel = options[selectedIndex]?.label;
    const query = popup?.query?.toLocaleLowerCase();
    const visibleOptions = query
        ? options.filter((option) =>
              option.label.toLocaleLowerCase().includes(query),
          )
        : options;
    const requestedIndex =
        expanded && popup.activeValue !== null
            ? visibleOptions.findIndex(
                  (option) =>
                      !option.disabled && option.value === popup.activeValue,
              )
            : -1;
    const activeIndex =
        expanded && popup.query !== null && requestedIndex < 0
            ? nextEnabledIndex(visibleOptions, -1, 1)
            : requestedIndex;
    const activeId = activeIndex < 0 ? undefined : `${listId}-${activeIndex}`;

    useEffect(() => {
        const field = root.current;
        if (!expanded || !field) return;
        const ownerDocument = field.ownerDocument;
        const onPointerDown = (event: PointerEvent) => {
            if (!event.composedPath().includes(field)) {
                typeahead.current.prefix = "";
                setPopup(null);
            }
        };
        ownerDocument.addEventListener("pointerdown", onPointerDown, true);
        return () =>
            ownerDocument.removeEventListener(
                "pointerdown",
                onPointerDown,
                true,
            );
    }, [expanded]);

    useEffect(() => {
        if (activeId) {
            root.current?.ownerDocument
                .getElementById(activeId)
                ?.scrollIntoView?.({ block: "nearest" });
        }
    }, [activeId]);

    function dismiss() {
        typeahead.current.prefix = "";
        setPopup(null);
    }

    function activate(index: number) {
        setPopup({
            query: popup?.query ?? null,
            activeValue: visibleOptions[index]?.value ?? null,
        });
    }

    function accept(option: ChoiceOption) {
        if (option.disabled) return;
        root.current?.ownerDocument.getElementById(id)?.focus();
        dismiss();
        if (option.value !== value) onValueChange(option.value);
    }

    function toggle() {
        if (expanded) {
            if (kind === "select") dismiss();
            return;
        }
        activate(
            selectedIndex >= 0
                ? selectedIndex
                : nextEnabledIndex(options, -1, 1),
        );
    }

    function onKeyDown(
        event: KeyboardEvent<HTMLInputElement | HTMLButtonElement>,
    ) {
        if (event.nativeEvent.isComposing) return;
        if (event.key === "Tab") {
            if (expanded) dismiss();
            return;
        }
        if (event.key === "Escape" && expanded) {
            event.preventDefault();
            event.stopPropagation();
            dismiss();
            return;
        }
        if (event.altKey || event.ctrlKey || event.metaKey) return;

        const { key } = event;
        if (key === "ArrowDown" || key === "ArrowUp") {
            event.preventDefault();
            const direction = key === "ArrowDown" ? 1 : -1;
            const edge = direction === 1 ? -1 : visibleOptions.length;
            activate(
                !expanded && selectedIndex >= 0
                    ? selectedIndex
                    : nextEnabledIndex(
                          visibleOptions,
                          activeIndex < 0 ? edge : activeIndex,
                          direction,
                      ),
            );
            return;
        }
        if (kind === "select" && (key === "Home" || key === "End")) {
            event.preventDefault();
            activate(
                key === "Home"
                    ? nextEnabledIndex(visibleOptions, -1, 1)
                    : nextEnabledIndex(
                          visibleOptions,
                          visibleOptions.length,
                          -1,
                      ),
            );
            return;
        }
        if (key === "Enter" || (key === " " && kind === "select")) {
            if (expanded) {
                event.preventDefault();
                const option = visibleOptions[activeIndex];
                if (option) accept(option);
            } else if (kind === "select") {
                event.preventDefault();
                toggle();
            }
            return;
        }
        if (kind === "select" && key.length === 1) {
            event.preventDefault();
            const letter = key.toLocaleLowerCase();
            const previous = typeahead.current;
            const prefix =
                event.timeStamp - previous.time < TYPEAHEAD_TIMEOUT_MS &&
                previous.prefix !== letter
                    ? previous.prefix + letter
                    : letter;
            typeahead.current = { prefix, time: event.timeStamp };
            const start = expanded ? activeIndex : selectedIndex;
            const index = nextEnabledIndex(
                visibleOptions,
                prefix === letter || start < 0 ? start : start - 1,
                1,
                (option) => option.label.toLocaleLowerCase().startsWith(prefix),
            );
            if (index >= 0) activate(index);
        }
    }

    const controlProps = {
        id,
        role: "combobox",
        className: styles.controlInput,
        disabled,
        "aria-labelledby": labelId,
        "aria-describedby": description ? descriptionId : undefined,
        "aria-expanded": expanded,
        "aria-controls": listId,
        "aria-activedescendant": activeId,
        onKeyDown,
        onClick: toggle,
        onBlur: dismiss,
    } as const;

    return (
        <div className={styles.field} ref={root}>
            <label id={labelId} htmlFor={id} className={styles.label}>
                {label}
            </label>
            <div className={styles.popupAnchor}>
                <div className={styles.control}>
                    {kind === "combobox" ? (
                        <input
                            {...controlProps}
                            type="text"
                            autoComplete="off"
                            aria-autocomplete="list"
                            placeholder={placeholder}
                            value={popup?.query ?? selectedLabel ?? ""}
                            onChange={(event) =>
                                setPopup({
                                    query: event.currentTarget.value,
                                    activeValue: null,
                                })
                            }
                        />
                    ) : (
                        <button
                            {...controlProps}
                            type="button"
                            data-placeholder={selectedLabel === undefined}
                        >
                            {selectedLabel ?? placeholder}
                        </button>
                    )}
                </div>
                <div className={styles.popup} hidden={!expanded}>
                    <div
                        id={listId}
                        role="listbox"
                        aria-labelledby={labelId}
                        className={styles.listbox}
                        hidden={visibleOptions.length === 0}
                    >
                        {expanded &&
                            visibleOptions.map((option, index) => (
                                <button
                                    key={option.value}
                                    id={`${listId}-${index}`}
                                    type="button"
                                    role="option"
                                    tabIndex={-1}
                                    className={styles.option}
                                    disabled={option.disabled}
                                    aria-selected={
                                        !option.disabled &&
                                        option.value === value
                                    }
                                    data-active={index === activeIndex}
                                    onMouseDown={(event) =>
                                        event.preventDefault()
                                    }
                                    onClick={() => accept(option)}
                                >
                                    {option.label}
                                </button>
                            ))}
                    </div>
                    {expanded && visibleOptions.length === 0 && (
                        <p role="status" className={styles.noOptions}>
                            No matching options
                        </p>
                    )}
                </div>
            </div>
            {description && (
                <p id={descriptionId} className={styles.description}>
                    {description}
                </p>
            )}
        </div>
    );
}

export function Select(props: ChoicePopupProps) {
    return <ChoicePopup kind="select" {...props} />;
}

export function Combobox(props: ChoicePopupProps) {
    return <ChoicePopup kind="combobox" {...props} />;
}

export interface ChipProps {
    label: string;
    pressed: boolean;
    onPressedChange: (pressed: boolean) => void;
    disabled?: boolean;
}

export function Chip({ label, pressed, onPressedChange, disabled }: ChipProps) {
    return (
        <button
            type="button"
            className={styles.chip}
            aria-pressed={pressed}
            disabled={disabled}
            onClick={() => onPressedChange(!pressed)}
        >
            {label}
        </button>
    );
}

export interface FilterBarProps extends NamedField {
    options: readonly ChoiceOption[];
    value: readonly string[];
    onValueChange: (value: string[]) => void;
    disabled?: boolean;
    children?: ReactNode;
}

export function FilterBar({
    label,
    options,
    value,
    onValueChange,
    description,
    disabled,
    children,
}: FilterBarProps) {
    const id = useId();
    return (
        <fieldset
            className={styles.group}
            disabled={disabled}
            aria-describedby={description ? id : undefined}
        >
            <legend className={styles.label}>{label}</legend>
            {description && (
                <p id={id} className={styles.groupDescription}>
                    {description}
                </p>
            )}
            <div className={styles.filters}>
                {children}
                {options.map((option) => (
                    <Chip
                        key={option.value}
                        label={option.label}
                        pressed={value.includes(option.value)}
                        disabled={option.disabled}
                        onPressedChange={(pressed) =>
                            onValueChange(
                                pressed
                                    ? [...value, option.value]
                                    : value.filter(
                                          (item) => item !== option.value,
                                      ),
                            )
                        }
                    />
                ))}
            </div>
        </fieldset>
    );
}

export interface TabOption extends ChoiceOption {
    panel: ReactNode;
}

export interface TabsProps extends NamedField {
    options: readonly TabOption[];
    value: string | null;
    onValueChange: (value: string) => void;
}

export function Tabs({
    label,
    description,
    options,
    value,
    onValueChange,
}: TabsProps) {
    const id = useId();
    const labelId = `${id}-label`;
    const descriptionId = `${id}-description`;
    const [focusedValue, setFocusedValue] = useState<string | null>(null);
    const selectedIndex = options.findIndex(
        (option) => !option.disabled && option.value === value,
    );
    const activeIndex =
        selectedIndex >= 0 ? selectedIndex : nextEnabledIndex(options, -1, 1);
    const focusedIndex = options.findIndex(
        (option) => !option.disabled && option.value === focusedValue,
    );
    const focusIndex = focusedIndex < 0 ? activeIndex : focusedIndex;

    function onTabKeyDown(
        event: KeyboardEvent<HTMLButtonElement>,
        index: number,
    ) {
        if (event.altKey || event.ctrlKey || event.metaKey) return;

        let next: number;
        switch (event.key) {
            case "ArrowLeft":
            case "ArrowRight": {
                const rtl =
                    getComputedStyle(event.currentTarget).direction === "rtl";
                const direction = (event.key === "ArrowRight") !== rtl ? 1 : -1;
                next = nextEnabledIndex(options, index, direction);
                break;
            }
            case "Home":
                next = nextEnabledIndex(options, -1, 1);
                break;
            case "End":
                next = nextEnabledIndex(options, options.length, -1);
                break;
            default:
                return;
        }
        event.preventDefault();
        event.currentTarget.ownerDocument
            .getElementById(`${id}-tab-${next}`)
            ?.focus();
    }

    return (
        <div className={styles.tabs}>
            <span id={labelId} className={styles.label}>
                {label}
            </span>
            {description && (
                <p id={descriptionId} className={styles.description}>
                    {description}
                </p>
            )}
            <div
                role="tablist"
                aria-labelledby={labelId}
                aria-describedby={description ? descriptionId : undefined}
                className={styles.tabList}
                onBlur={(event) => {
                    if (!event.currentTarget.contains(event.relatedTarget)) {
                        setFocusedValue(null);
                    }
                }}
            >
                {options.map((option, index) => (
                    <button
                        key={option.value}
                        id={`${id}-tab-${index}`}
                        role="tab"
                        type="button"
                        disabled={option.disabled}
                        aria-selected={index === activeIndex}
                        aria-controls={`${id}-panel-${index}`}
                        tabIndex={index === focusIndex ? 0 : -1}
                        className={styles.tab}
                        onFocus={() => setFocusedValue(option.value)}
                        onKeyDown={(event) => onTabKeyDown(event, index)}
                        onClick={() => {
                            if (option.value !== value) {
                                onValueChange(option.value);
                            }
                        }}
                    >
                        {option.label}
                    </button>
                ))}
            </div>
            {options.map((option, index) => (
                <div
                    key={option.value}
                    id={`${id}-panel-${index}`}
                    role="tabpanel"
                    aria-labelledby={`${id}-tab-${index}`}
                    tabIndex={index === activeIndex ? 0 : -1}
                    hidden={index !== activeIndex}
                    className={styles.tabPanel}
                >
                    {option.panel}
                </div>
            ))}
        </div>
    );
}
