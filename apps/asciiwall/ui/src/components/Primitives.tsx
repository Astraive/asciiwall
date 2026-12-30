import {
    cloneElement,
    useEffect,
    useId,
    useState,
    type ComponentPropsWithRef,
    type ReactElement,
    type ReactNode,
} from "react";
import styles from "./Primitives.module.css";

export type ButtonProps = Omit<ComponentPropsWithRef<"button">, "size"> & {
    variant?: "primary" | "secondary" | "ghost" | "danger";
    size?: "sm" | "md" | "lg";
    loading?: boolean;
};

export function Button({
    children,
    className,
    variant = "secondary",
    size = "md",
    loading = false,
    type = "button",
    disabled,
    "aria-busy": busy,
    ...props
}: ButtonProps) {
    return (
        <button
            {...props}
            type={type}
            className={`${styles.button} ${className ?? ""}`}
            data-variant={variant}
            data-size={size}
            disabled={disabled || loading}
            aria-busy={loading || busy}
        >
            {loading ? (
                <span className={styles.spinner} aria-hidden="true" />
            ) : null}
            {children}
        </button>
    );
}

export type TooltipProps = {
    content: ReactNode;
    children: ReactElement<{
        "aria-label"?: string;
        "aria-describedby"?: string;
    }>;
};

export function Tooltip({ content, children }: TooltipProps) {
    const id = useId();
    const [hovered, setHovered] = useState(false);
    const [focused, setFocused] = useState(false);
    const [dismissed, setDismissed] = useState(false);
    const open = !dismissed && (hovered || focused);
    const describedBy = children.props["aria-describedby"];
    const associate = content !== children.props["aria-label"];

    useEffect(() => {
        if (!open) return;
        const dismiss = (event: KeyboardEvent) => {
            if (event.key === "Escape") setDismissed(true);
        };
        window.addEventListener("keydown", dismiss);
        return () => window.removeEventListener("keydown", dismiss);
    }, [open]);

    return (
        <span
            className={styles.tooltipAnchor}
            onPointerEnter={(event) => {
                if (event.pointerType !== "touch") setHovered(true);
            }}
            onPointerLeave={() => {
                setHovered(false);
                if (!focused) setDismissed(false);
            }}
            onFocus={() => setFocused(true)}
            onBlur={() => {
                setFocused(false);
                if (!hovered) setDismissed(false);
            }}
        >
            {cloneElement(children, {
                "aria-describedby": associate
                    ? `${describedBy ? `${describedBy} ` : ""}${id}`
                    : describedBy,
            })}
            <span
                className={styles.tooltip}
                id={id}
                role="tooltip"
                hidden={!open}
            >
                {content}
            </span>
        </span>
    );
}

export type IconButtonProps = Omit<ButtonProps, "aria-label" | "children"> & {
    label: string;
    icon: ReactNode;
    tooltip?: ReactNode;
};

export function IconButton({
    label,
    icon,
    tooltip = label,
    variant = "ghost",
    className,
    ...props
}: IconButtonProps) {
    return (
        <Tooltip content={tooltip}>
            <Button
                {...props}
                variant={variant}
                className={`${styles.iconButton} ${className ?? ""}`}
                aria-label={label}
            >
                {!props.loading ? <span aria-hidden="true">{icon}</span> : null}
            </Button>
        </Tooltip>
    );
}

export function Kbd(props: ComponentPropsWithRef<"kbd">) {
    return (
        <kbd {...props} className={`${styles.kbd} ${props.className ?? ""}`} />
    );
}

export type PageHeaderProps = {
    title: string;
    subtitle?: ReactNode;
    action?: ReactNode;
};

export function PageHeader({ title, subtitle, action }: PageHeaderProps) {
    return (
        <header className={styles.pageHeader}>
            <div>
                <h1 className={styles.pageTitle}>{title}</h1>
                {subtitle != null ? (
                    <p className={styles.subtitle}>{subtitle}</p>
                ) : null}
            </div>
            {action}
        </header>
    );
}

const statuses = {
    live: { label: "Live", icon: "●" },
    paused: { label: "Paused", icon: "⏸" },
    "preview-only": { label: "Preview only", icon: "◉" },
    "static-fallback": { label: "Static fallback", icon: "▧" },
    stopped: { label: "Stopped", icon: "■" },
} as const;

export type StatusPillProps = {
    state: keyof typeof statuses;
};

export function StatusPill({ state }: StatusPillProps) {
    const { label, icon } = statuses[state];
    return (
        <span className={styles.statusPill} data-state={state}>
            <span className={styles.statusIcon} aria-hidden="true">
                {icon}
            </span>
            {label}
        </span>
    );
}

export function Card(props: ComponentPropsWithRef<"div">) {
    return (
        <div {...props} className={`${styles.card} ${props.className ?? ""}`} />
    );
}

export type MediaCardProps = {
    title: string;
    thumbnail: ReactNode;
    meta?: ReactNode;
    badges?: ReactNode;
    actions?: ReactNode;
    className?: string;
};

export function MediaCard({
    title,
    thumbnail,
    meta,
    badges,
    actions,
    className,
}: MediaCardProps) {
    const titleId = useId();
    return (
        <article
            className={`${styles.card} ${styles.mediaCard} ${className ?? ""}`}
            aria-labelledby={titleId}
        >
            <div className={styles.thumbnail}>{thumbnail}</div>
            <div className={styles.mediaTitleRow}>
                <h3 className={styles.mediaTitle} id={titleId}>
                    {title}
                </h3>
                {badges != null ? (
                    <div className={styles.badges}>{badges}</div>
                ) : null}
            </div>
            {meta != null ? (
                <div className={styles.mediaMeta}>{meta}</div>
            ) : null}
            {actions != null ? (
                <div className={styles.mediaActions}>{actions}</div>
            ) : null}
        </article>
    );
}

export type ProvenanceRowProps = {
    requested: ReactNode;
    effective: ReactNode;
    source: ReactNode;
    reason?: ReactNode;
};

export function ProvenanceRow({
    requested,
    effective,
    source,
    reason,
}: ProvenanceRowProps) {
    return (
        <dl className={styles.provenance}>
            <div>
                <dt>Requested</dt>
                <dd>{requested}</dd>
            </div>
            <div>
                <dt>Effective</dt>
                <dd>{effective}</dd>
            </div>
            <div>
                <dt>Source</dt>
                <dd>{source}</dd>
            </div>
            {reason != null ? (
                <div>
                    <dt>Reason</dt>
                    <dd>{reason}</dd>
                </div>
            ) : null}
        </dl>
    );
}
