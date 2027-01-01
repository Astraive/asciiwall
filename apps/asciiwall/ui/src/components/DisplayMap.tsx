import type { KeyboardEvent } from "react";
import styles from "./DisplayMap.module.css";

export type Display = {
    id: string;
    label: string;
    status: string;
    x: number;
    y: number;
    width: number;
    height: number;
};

type DisplayMapProps = {
    label: string;
    displays: readonly Display[];
    value: string;
    onChange: (id: string) => void;
};

export function DisplayMap({
    label,
    displays,
    value,
    onChange,
}: DisplayMapProps) {
    if (displays.length === 0) return <p>No displays available.</p>;

    const bounds = displays.reduce(
        (box, display) => ({
            left: Math.min(box.left, display.x),
            top: Math.min(box.top, display.y),
            right: Math.max(box.right, display.x + display.width),
            bottom: Math.max(box.bottom, display.y + display.height),
        }),
        { left: Infinity, top: Infinity, right: -Infinity, bottom: -Infinity },
    );
    const checked = displays.findIndex(({ id }) => id === value);
    const width = bounds.right - bounds.left;
    const height = bounds.bottom - bounds.top;
    const padding = Math.max(width, height) / 32;

    function onKeyDown(event: KeyboardEvent<SVGGElement>, index: number) {
        let next: number;
        switch (event.key) {
            case "ArrowUp":
            case "ArrowLeft":
                next = (index + displays.length - 1) % displays.length;
                break;
            case "ArrowDown":
            case "ArrowRight":
                next = (index + 1) % displays.length;
                break;
            case "Home":
                next = 0;
                break;
            case "End":
                next = displays.length - 1;
                break;
            case " ":
            case "Enter":
                next = index;
                break;
            default:
                return;
        }
        event.preventDefault();
        const display = displays[next];
        if (!display) return;
        onChange(display.id);
        const radios =
            event.currentTarget.parentElement?.querySelectorAll<SVGGElement>(
                '[role="radio"]',
            );
        radios?.item(next)?.focus();
    }

    return (
        <svg
            className={styles.map}
            role="radiogroup"
            aria-label={label}
            viewBox={`${bounds.left - padding} ${bounds.top - padding} ${width + 2 * padding} ${height + 2 * padding}`}
        >
            {displays.map((display, index) => {
                const {
                    id,
                    label: name,
                    status,
                    x,
                    y,
                    width,
                    height,
                } = display;
                return (
                    <g
                        key={id}
                        role="radio"
                        aria-checked={index === checked}
                        aria-label={`${name}, ${status}`}
                        tabIndex={
                            index === (checked < 0 ? 0 : checked) ? 0 : -1
                        }
                        className={styles.display}
                        onClick={() => onChange(id)}
                        onKeyDown={(event) => onKeyDown(event, index)}
                    >
                        <rect
                            x={x + padding / 5}
                            y={y + padding / 5}
                            width={Math.max(1, width - (2 * padding) / 5)}
                            height={Math.max(1, height - (2 * padding) / 5)}
                            rx={padding / 3}
                            vectorEffect="non-scaling-stroke"
                        />
                        <text
                            x={x + width / 2}
                            y={y + height / 2}
                            textAnchor="middle"
                            dominantBaseline="middle"
                            fontSize={padding * 0.9}
                            aria-hidden="true"
                        >
                            {index + 1}
                        </text>
                    </g>
                );
            })}
        </svg>
    );
}
