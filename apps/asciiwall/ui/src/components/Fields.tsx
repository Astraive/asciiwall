import { useEffect, useId, useRef, useState } from "react";
import type { ChangeEvent, KeyboardEvent } from "react";
import styles from "./Fields.module.css";

interface FieldProps {
    label: string;
    description?: string;
    disabled?: boolean;
}

function describedBy(...ids: (string | false | undefined)[]) {
    return ids.filter(Boolean).join(" ") || undefined;
}

export interface TextFieldProps extends FieldProps {
    value: string;
    onChange: (value: string) => void;
    placeholder?: string;
    name?: string;
    required?: boolean;
    error?: string;
    maxLength?: number;
}

export function TextField(props: TextFieldProps) {
    return <TextControl {...props} />;
}

export interface SearchFieldProps extends TextFieldProps {
    /** Disable the window-local shortcut for a secondary search field. */
    shortcut?: boolean;
}

const EDITOR_SELECTOR =
    'input, textarea, select, [role="textbox"], [role="searchbox"], [role="combobox"], [role="spinbutton"]';

function isEditing(target: EventTarget | null) {
    if (!(target instanceof Element)) return false;
    if (target.closest(EDITOR_SELECTOR)) return true;
    const editable = target.closest("[contenteditable]");
    return (
        editable?.matches(
            '[contenteditable=""], [contenteditable="true" i], [contenteditable="plaintext-only" i]',
        ) ?? false
    );
}

export function SearchField({ shortcut = true, ...props }: SearchFieldProps) {
    return <TextControl {...props} variant="search" shortcut={shortcut} />;
}

function TextControl({
    label,
    description,
    disabled,
    value,
    onChange,
    placeholder,
    name,
    required,
    error,
    maxLength,
    variant = "text",
    shortcut,
}: TextFieldProps & { variant?: "text" | "search"; shortcut?: boolean }) {
    const id = useId();
    const input = useRef<HTMLInputElement>(null);
    const search = variant === "search";
    const hasShortcut = search && shortcut && !disabled;

    useEffect(() => {
        const control = input.current;
        const ownerWindow = control?.ownerDocument.defaultView;
        if (!hasShortcut || !control || !ownerWindow) return;

        const focusSearch = (event: globalThis.KeyboardEvent) => {
            if (
                event.key !== "/" ||
                event.defaultPrevented ||
                event.isComposing ||
                event.altKey ||
                event.ctrlKey ||
                event.metaKey ||
                isEditing(control.ownerDocument.activeElement) ||
                event.composedPath().some(isEditing)
            ) {
                return;
            }
            event.preventDefault();
            control.focus();
        };

        ownerWindow.addEventListener("keydown", focusSearch);
        return () => ownerWindow.removeEventListener("keydown", focusSearch);
    }, [hasShortcut]);

    const control = (
        <input
            ref={input}
            className={
                search ? `${styles.input} ${styles.search}` : styles.input
            }
            type={variant}
            id={id}
            name={name}
            required={required}
            disabled={disabled}
            value={value}
            placeholder={placeholder}
            maxLength={maxLength}
            aria-keyshortcuts={hasShortcut ? "/" : undefined}
            aria-invalid={Boolean(error) || undefined}
            aria-describedby={describedBy(
                description && `${id}-description`,
                error && `${id}-error`,
            )}
            onChange={(event) => onChange(event.currentTarget.value)}
        />
    );

    return (
        <div className={styles.field}>
            <label className={styles.label} htmlFor={id}>
                {label}
            </label>
            {search ? (
                <div className={styles.row}>
                    {control}
                    {value && !disabled ? (
                        <button
                            type="button"
                            className={styles.chip}
                            aria-label={`Clear ${label}`}
                            onClick={() => {
                                input.current?.focus();
                                onChange("");
                            }}
                        >
                            Clear
                        </button>
                    ) : hasShortcut ? (
                        <kbd aria-hidden="true" className={styles.shortcut}>
                            /
                        </kbd>
                    ) : null}
                </div>
            ) : (
                control
            )}
            {description && (
                <span className={styles.detail} id={`${id}-description`}>
                    {description}
                </span>
            )}
            {error && <FieldError id={`${id}-error`} error={error} />}
        </div>
    );
}

function FieldError({ id, error }: { id: string; error: string }) {
    return (
        <span id={id} className={styles.error} role="alert">
            {error}
        </span>
    );
}

function useEntry(
    value: string,
    validate: (text: string) => string | undefined,
) {
    const [draft, setDraft] = useState<{ text: string; error?: string } | null>(
        null,
    );

    function commit() {
        if (!draft || draft.error) return;
        const error = validate(draft.text);
        setDraft(error ? { text: draft.text, error } : null);
    }

    return {
        error: draft?.error,
        reset: () => setDraft(null),
        inputProps: {
            value: draft?.text ?? value,
            onChange: (event: ChangeEvent<HTMLInputElement>) =>
                setDraft({ text: event.currentTarget.value }),
            onBlur: commit,
            onKeyDown: (event: KeyboardEvent<HTMLInputElement>) => {
                if (!draft || event.nativeEvent.isComposing) return;
                if (event.key === "Enter") {
                    event.preventDefault();
                    commit();
                } else if (event.key === "Escape") {
                    event.preventDefault();
                    event.stopPropagation();
                    setDraft(null);
                }
            },
        },
    };
}

export interface NumberFieldProps extends FieldProps {
    value: number;
    onChange: (value: number) => void;
    min: number;
    max: number;
    defaultValue: number;
    unit?: string;
    integer?: boolean;
}

export interface SliderProps extends NumberFieldProps {
    /** Keyboard increment; defaults to one integer or one hundredth of the range. */
    step?: number;
}

const INTEGER = /^[+-]?\d+$/;
const NUMBER = /^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?$/i;

function withUnit(value: number, unit?: string) {
    return unit ? `${value} ${unit}` : String(value);
}

function sliderKeyValue(
    key: string,
    value: number,
    min: number,
    max: number,
    step: number,
) {
    switch (key) {
        case "ArrowUp":
        case "ArrowRight":
            return Math.min(value + step, max);
        case "ArrowDown":
        case "ArrowLeft":
            return Math.max(value - step, min);
        case "PageUp":
            return Math.min(value + step * 10, max);
        case "PageDown":
            return Math.max(value - step * 10, min);
        case "Home":
            return min;
        case "End":
            return max;
        default:
            return undefined;
    }
}

export function NumberField(props: NumberFieldProps) {
    return <NumericControl {...props} />;
}

export function Slider({ step, ...props }: SliderProps) {
    const sliderStep =
        step ?? (props.integer ? 1 : (props.max - props.min) / 100);
    return <NumericControl {...props} sliderStep={sliderStep} />;
}

function NumericControl({
    label,
    description,
    disabled,
    value,
    onChange,
    min,
    max,
    defaultValue,
    unit,
    integer,
    sliderStep,
}: NumberFieldProps & { sliderStep?: number }) {
    const id = useId();
    const hasSlider = sliderStep !== undefined;
    const rangeId = `${id}-range`;
    const entry = useEntry(String(value), (text) => {
        const trimmed = text.trim();
        const number = Number(trimmed);
        if (
            !(integer ? INTEGER : NUMBER).test(trimmed) ||
            !Number.isFinite(number)
        ) {
            return integer ? "Enter a whole number." : "Enter a finite number.";
        }
        if (number < min || number > max) {
            return `Enter a value from ${min} to ${withUnit(max, unit)}.`;
        }
        if (number !== value) onChange(number);
    });
    const detailId = `${id}-details`;

    function selectValue(next: number) {
        entry.reset();
        if (next !== value) onChange(next);
    }

    return (
        <div className={styles.field}>
            <label className={styles.label} htmlFor={hasSlider ? rangeId : id}>
                {label}
            </label>
            <div className={styles.row}>
                {hasSlider && (
                    <input
                        id={rangeId}
                        className={styles.range}
                        type="range"
                        min={min}
                        max={max}
                        step={integer ? 1 : "any"}
                        disabled={disabled}
                        value={value}
                        aria-valuetext={
                            unit ? withUnit(value, unit) : undefined
                        }
                        aria-describedby={detailId}
                        onChange={(event) =>
                            selectValue(event.currentTarget.valueAsNumber)
                        }
                        onKeyDown={(event) => {
                            const next = sliderKeyValue(
                                event.key,
                                value,
                                min,
                                max,
                                sliderStep,
                            );
                            if (next === undefined) return;
                            event.preventDefault();
                            selectValue(next);
                        }}
                    />
                )}
                <input
                    {...entry.inputProps}
                    className={`${styles.input} ${styles.number}`}
                    id={id}
                    inputMode={integer ? "numeric" : "decimal"}
                    disabled={disabled}
                    aria-label={hasSlider ? `${label} value` : undefined}
                    aria-invalid={Boolean(entry.error) || undefined}
                    aria-describedby={describedBy(
                        detailId,
                        entry.error && `${id}-error`,
                    )}
                />
                {unit && <span className={styles.unit}>{unit}</span>}
                <button
                    type="button"
                    className={styles.chip}
                    disabled={disabled}
                    aria-label={`Reset ${label} to default`}
                    onClick={() => selectValue(defaultValue)}
                >
                    Reset
                </button>
            </div>
            <span className={styles.detail} id={detailId}>
                {min}–{withUnit(max, unit)} · Default:{" "}
                {withUnit(defaultValue, unit)}
                {value === defaultValue ? " (current)" : ""}
                {description ? ` · ${description}` : ""}
            </span>
            {entry.error && (
                <FieldError id={`${id}-error`} error={entry.error} />
            )}
        </div>
    );
}

export interface ColorPreset {
    label: string;
    value: string;
}

export interface ColorFieldProps extends FieldProps {
    value: string;
    onChange: (value: string) => void;
    presets?: readonly ColorPreset[];
    contrastAgainst?: string;
}

const HEX_COLOR = /^#?([0-9a-f]{3}|[0-9a-f]{6})$/i;

function normalizeHex(text: string) {
    const digits = HEX_COLOR.exec(text.trim())?.[1]?.toLowerCase();
    if (!digits) return undefined;
    return `#${digits.length === 3 ? digits.replace(/./g, "$&$&") : digits}`;
}

function luminance(color: string) {
    const rgb = Number.parseInt(color.slice(1), 16);
    function linear(channel: number) {
        const srgb = (channel & 255) / 255;
        return srgb <= 0.04045 ? srgb / 12.92 : ((srgb + 0.055) / 1.055) ** 2.4;
    }
    return (
        0.2126 * linear(rgb >> 16) +
        0.7152 * linear(rgb >> 8) +
        0.0722 * linear(rgb)
    );
}

function contrastRatio(color: string, against: string) {
    const a = luminance(color);
    const b = luminance(against);
    return ((Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05)).toFixed(2);
}

export function ColorField({
    label,
    description,
    disabled,
    value,
    onChange,
    presets,
    contrastAgainst,
}: ColorFieldProps) {
    const id = useId();
    const color = normalizeHex(value);
    const against = contrastAgainst && normalizeHex(contrastAgainst);
    const contrast = color && against && contrastRatio(color, against);
    const entry = useEntry(color ?? value, (text) => {
        const next = normalizeHex(text);
        if (!next) return "Enter a hex color such as #FFB547 or #FFF.";
        if (next !== color) onChange(next);
    });
    const detail = describedBy(
        description && `${id}-description`,
        contrast && `${id}-contrast`,
    );

    function selectColor(next: string) {
        entry.reset();
        if (next !== color) onChange(next);
    }

    return (
        <fieldset className={styles.field} disabled={disabled}>
            <legend className={`${styles.label} ${styles.legend}`}>
                {label}
            </legend>
            <div className={styles.row}>
                <input
                    type="color"
                    className={styles.swatch}
                    value={color ?? ""}
                    aria-label={`${label} swatch`}
                    aria-describedby={detail}
                    onChange={(event) => selectColor(event.currentTarget.value)}
                />
                <input
                    {...entry.inputProps}
                    className={`${styles.input} ${styles.hex}`}
                    placeholder="#RRGGBB"
                    aria-label={`${label} hex`}
                    aria-invalid={Boolean(entry.error) || undefined}
                    aria-describedby={describedBy(
                        detail,
                        entry.error && `${id}-error`,
                    )}
                    spellCheck={false}
                />
            </div>
            {presets?.length ? (
                <div
                    className={styles.chips}
                    role="group"
                    aria-label={`${label} presets`}
                >
                    {presets.map((preset) => {
                        const hex = normalizeHex(preset.value);
                        return (
                            <button
                                key={`${preset.label}:${preset.value}`}
                                type="button"
                                className={styles.chip}
                                disabled={!hex}
                                aria-pressed={Boolean(hex && hex === color)}
                                aria-description={
                                    hex
                                        ? undefined
                                        : "This preset has an invalid hex color."
                                }
                                onClick={() => {
                                    if (hex) selectColor(hex);
                                }}
                            >
                                {hex && (
                                    <svg
                                        aria-hidden="true"
                                        width="16"
                                        height="16"
                                        viewBox="0 0 16 16"
                                    >
                                        <rect
                                            width="16"
                                            height="16"
                                            rx="4"
                                            fill={hex}
                                        />
                                    </svg>
                                )}
                                {preset.label}
                            </button>
                        );
                    })}
                </div>
            ) : null}
            {description && (
                <span className={styles.detail} id={`${id}-description`}>
                    {description}
                </span>
            )}
            {contrast && (
                <span className={styles.detail} id={`${id}-contrast`}>
                    Contrast against {against}: {contrast}:1
                </span>
            )}
            {entry.error && (
                <FieldError id={`${id}-error`} error={entry.error} />
            )}
        </fieldset>
    );
}

export interface GlyphOption {
    id: string;
    label: string;
    glyphs: string;
    density: string;
}

export interface GlyphPickerProps extends FieldProps {
    value: string;
    onChange: (id: string) => void;
    options: readonly GlyphOption[];
}

function GlyphChip({
    option,
    name,
    selected,
    onChange,
}: {
    option: GlyphOption;
    name: string;
    selected: boolean;
    onChange: GlyphPickerProps["onChange"];
}) {
    const densityId = useId();
    return (
        <label className={styles.glyphChip}>
            <input
                className={styles.glyphRadio}
                type="radio"
                name={name}
                value={option.id}
                checked={selected}
                aria-describedby={densityId}
                onChange={() => onChange(option.id)}
            />
            <span className={`${styles.chip} ${styles.glyph}`}>
                {option.label}
                <span className={styles.glyphPreview} aria-hidden="true">
                    {option.glyphs}
                </span>
            </span>
            <span id={densityId} hidden>
                {option.density}
            </span>
        </label>
    );
}

export function GlyphPicker({
    label,
    description,
    disabled,
    value,
    onChange,
    options,
}: GlyphPickerProps) {
    const id = useId();
    return (
        <fieldset
            className={styles.field}
            disabled={disabled}
            aria-describedby={description ? `${id}-description` : undefined}
        >
            <legend className={`${styles.label} ${styles.legend}`}>
                {label}
            </legend>
            <div className={styles.chips}>
                {options.map((option) => (
                    <GlyphChip
                        key={option.id}
                        option={option}
                        name={id}
                        selected={option.id === value}
                        onChange={onChange}
                    />
                ))}
            </div>
            {description && (
                <span className={styles.detail} id={`${id}-description`}>
                    {description}
                </span>
            )}
        </fieldset>
    );
}
