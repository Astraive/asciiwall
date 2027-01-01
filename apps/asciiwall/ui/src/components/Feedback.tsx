import { useEffectEvent, useId, useLayoutEffect, useRef } from "react";
import type { ReactNode, RefObject } from "react";
import { Button } from "./Primitives";
import styles from "./Feedback.module.css";

export type FeedbackAction = {
    label: string;
    onClick: () => void;
};

type ModalProps = {
    open: boolean;
    onClose: () => void;
    title: string;
    description?: string;
};

export type DialogProps = ModalProps & {
    children?: ReactNode;
    actions?: ReactNode;
    closeLabel?: string;
    initialFocusRef?: RefObject<HTMLElement | null>;
};

export type SheetProps = DialogProps;

type ModalFrameProps = DialogProps & {
    kind: "dialog" | "confirm" | "sheet";
};

function ModalFrame({
    kind,
    open,
    onClose,
    title,
    description,
    children,
    actions,
    closeLabel = "Close",
    initialFocusRef,
}: ModalFrameProps) {
    const dialogRef = useRef<HTMLDialogElement>(null);
    const closeModalRef = useRef<(() => void) | null>(null);
    const titleId = useId();
    const descriptionId = useId();
    const focusInitialControl = useEffectEvent((dialog: HTMLDialogElement) => {
        const control = initialFocusRef?.current;
        if (control && dialog.contains(control)) control.focus();
    });

    useLayoutEffect(() => {
        if (!open) {
            // React restores commit focus before layout effects, but after
            // their cleanups. Wait until then to close a still-mounted dialog.
            closeModalRef.current?.();
            return;
        }

        const dialog = dialogRef.current;
        if (!dialog) return;

        const { ownerDocument } = dialog;
        const opener = ownerDocument.activeElement;
        closeModalRef.current = () => {
            closeModalRef.current = null;
            dialog.close();
            if (
                opener instanceof HTMLElement &&
                opener.isConnected &&
                ownerDocument.activeElement !== opener
            ) {
                opener.focus({ preventScroll: true });
            }
        };

        dialog.showModal();
        focusInitialControl(dialog);
    }, [open]);

    useLayoutEffect(() => () => closeModalRef.current?.(), []);

    return (
        <dialog
            ref={dialogRef}
            className={
                kind === "sheet"
                    ? `${styles.modal} ${styles.sheet}`
                    : styles.modal
            }
            role={kind === "confirm" ? "alertdialog" : undefined}
            aria-modal="true"
            aria-labelledby={titleId}
            aria-describedby={description ? descriptionId : undefined}
            onCancel={(event) => {
                event.preventDefault();
                onClose();
            }}
        >
            <header className={styles.header}>
                <h2 id={titleId} className={styles.title}>
                    {title}
                </h2>
                {kind !== "confirm" && (
                    <Button variant="ghost" size="sm" onClick={onClose}>
                        {closeLabel}
                    </Button>
                )}
            </header>
            {description && (
                <p id={descriptionId} className={styles.description}>
                    {description}
                </p>
            )}
            {children != null && <div className={styles.body}>{children}</div>}
            {actions != null && (
                <footer className={styles.actions}>{actions}</footer>
            )}
        </dialog>
    );
}

export function Dialog(props: DialogProps) {
    return <ModalFrame {...props} kind="dialog" />;
}

export function Sheet(props: SheetProps) {
    return <ModalFrame {...props} kind="sheet" />;
}

export type ConfirmDialogProps = ModalProps & {
    description: string;
    confirmLabel: string;
    onConfirm: () => void;
    cancelLabel?: string;
    variant?: "primary" | "danger";
};

export function ConfirmDialog({
    confirmLabel,
    onConfirm,
    cancelLabel = "Cancel",
    variant = "primary",
    ...modal
}: ConfirmDialogProps) {
    const cancelRef = useRef<HTMLButtonElement>(null);

    return (
        <ModalFrame
            {...modal}
            kind="confirm"
            initialFocusRef={cancelRef}
            actions={
                <>
                    <Button ref={cancelRef} onClick={modal.onClose}>
                        {cancelLabel}
                    </Button>
                    <Button variant={variant} onClick={onConfirm}>
                        {confirmLabel}
                    </Button>
                </>
            }
        />
    );
}

export type ToastProps = {
    message?: string;
    action?: FeedbackAction;
    label?: string;
};

/** Keep mounted when there is no message so later messages can be announced. */
export function Toast({
    message,
    action,
    label = "Notifications",
}: ToastProps) {
    return (
        <div className={styles.toast} data-active={message ? "" : undefined}>
            <div role="status" aria-label={label} aria-atomic="true">
                {message}
            </div>
            {message && action && (
                <Button size="sm" onClick={action.onClick}>
                    {action.label}
                </Button>
            )}
        </div>
    );
}

export type ProgressBarProps = {
    label: string;
    /** Omit value when progress cannot be measured. */
    value?: number;
    max?: number;
};

export function ProgressBar({ label, value, max = 100 }: ProgressBarProps) {
    const id = useId();

    return (
        <div className={styles.progress}>
            <label htmlFor={id}>{label}</label>
            <progress id={id} value={value} max={max} />
        </div>
    );
}

export type StepperProps = {
    label: string;
    steps: readonly string[];
    /** One-based position of the current step. */
    currentStep: number;
};

export function Stepper({ label, steps, currentStep }: StepperProps) {
    const labelId = useId();

    return (
        <div className={styles.stepper}>
            <div id={labelId}>{label}</div>
            <div>
                Step {currentStep} of {steps.length}
            </div>
            <ol className={styles.steps} aria-labelledby={labelId}>
                {steps.map((step, index) => (
                    <li
                        key={index}
                        aria-current={
                            index + 1 === currentStep ? "step" : undefined
                        }
                    >
                        {step}
                    </li>
                ))}
            </ol>
        </div>
    );
}

export type FeedbackStateProps = {
    title: string;
    description?: ReactNode;
    action?: FeedbackAction;
};

function StateContent({
    title,
    description,
    action,
    error = false,
}: FeedbackStateProps & { error?: boolean }) {
    const titleId = useId();

    return (
        <section className={styles.state} aria-labelledby={titleId}>
            <h2 id={titleId} className={styles.title}>
                {error && (
                    <span className={styles.errorSymbol} aria-hidden="true">
                        !{" "}
                    </span>
                )}
                {title}
            </h2>
            {description != null && (
                <div className={styles.description}>{description}</div>
            )}
            {action && (
                <div className={styles.actions}>
                    <Button onClick={action.onClick}>{action.label}</Button>
                </div>
            )}
        </section>
    );
}

export function EmptyState(props: FeedbackStateProps) {
    return <StateContent {...props} />;
}

export function ErrorState(props: FeedbackStateProps) {
    return <StateContent {...props} error />;
}

export type SkeletonProps = {
    label: string;
};

export function Skeleton({ label }: SkeletonProps) {
    return (
        <div className={styles.skeleton}>
            <div role="status" aria-label={label}>
                {label}
            </div>
            <div className={styles.placeholder} aria-hidden="true">
                <span />
                <span />
            </div>
        </div>
    );
}

const bannerSymbols = { info: "ⓘ", warning: "⚠", danger: "!" };

export type BannerProps = FeedbackStateProps & {
    tone?: keyof typeof bannerSymbols;
};

export function Banner({
    title,
    description,
    action,
    tone = "info",
}: BannerProps) {
    const titleId = useId();

    return (
        <section
            className={`${styles.banner} ${styles[tone]}`}
            aria-labelledby={titleId}
        >
            <span aria-hidden="true" className={styles.symbol}>
                {bannerSymbols[tone]}
            </span>
            <div>
                <h2 id={titleId} className={styles.title}>
                    {title}
                </h2>
                {description != null && (
                    <div className={styles.description}>{description}</div>
                )}
                {action && (
                    <div className={styles.actions}>
                        <Button size="sm" onClick={action.onClick}>
                            {action.label}
                        </Button>
                    </div>
                )}
            </div>
        </section>
    );
}
