import { useId, useState } from "react";
import { AsciiCanvas, type CellSnapshot } from "../components/AsciiCanvas";
import { SegmentedControl } from "../components/ChoiceFields";
import { StatusPill } from "../components/Primitives";
import styles from "./HomeMirror.module.css";
import { useWallpaperMirror, type ReadSnapshot } from "./useWallpaperMirror";

type MirrorState =
    | "live"
    | "paused"
    | "stopped"
    | "preview-only"
    | "static-fallback"
    | "unavailable"
    | "disconnected";

type Output = Readonly<{ id: string; label: string }>;

type HomeMirrorProps = {
    outputs: readonly Output[];
    readSnapshot: ReadSnapshot;
    state: MirrorState;
    reducedMotion?: boolean;
    cachedFrame?: { displayId: string; frame: CellSnapshot };
};

const noFrameMessage = {
    live: "Waiting for a presented frame from this output.",
    paused: "No frame is available for this output while wallpaper is paused.",
    stopped: "Start wallpaper to see a mirror of this output.",
    "preview-only":
        "No preview frame is available for this output. Animated desktop wallpaper is not active.",
    "static-fallback":
        "This output is using a static wallpaper instead of live animation.",
    unavailable: "The wallpaper mirror is not available for this output.",
    disconnected: "Reconnect to the wallpaper service to see this output.",
} satisfies Record<MirrorState, string>;

function MirrorStatus({
    state,
    stale = false,
}: {
    state: MirrorState;
    stale?: boolean;
}) {
    return (
        <div className={styles.status} role="status">
            {state === "unavailable" ? (
                <span>Unavailable</span>
            ) : state === "disconnected" ? (
                <span>Disconnected</span>
            ) : (
                <StatusPill state={state} />
            )}
            {stale ? (
                <span className={styles.detail}>Last known frame (stale)</span>
            ) : null}
        </div>
    );
}

function MirrorDisplay({
    output,
    readSnapshot,
    state,
    reducedMotion,
    cachedFrame,
}: Omit<HomeMirrorProps, "outputs"> & { output: Output | undefined }) {
    const [demandedOutput, setDemandedOutput] = useState<string | null>(null);
    const outputId = output?.id;
    const canRead =
        outputId !== undefined &&
        (state === "live" || state === "paused" || state === "preview-only");
    const { frame, stale } = useWallpaperMirror(
        readSnapshot,
        outputId ?? "",
        canRead && demandedOutput === outputId,
    );
    const still =
        state === "stopped" || state === "static-fallback"
            ? null
            : (frame ??
              (cachedFrame && cachedFrame.displayId === outputId
                  ? cachedFrame.frame
                  : null));
    const offline = state === "unavailable" || state === "disconnected";

    return (
        <>
            <MirrorStatus
                state={state}
                stale={still !== null && (stale || offline)}
            />
            {/* Reset painted pixels without restarting the reader's request queue. */}
            {output && (canRead || still) ? (
                <AsciiCanvas
                    key={output.id}
                    label={`Wallpaper mirror for ${output.label}`}
                    frame={still}
                    className={styles.preview}
                    onVisibilityChange={
                        canRead
                            ? (active) => {
                                  if (active) {
                                      setDemandedOutput(output.id);
                                  } else {
                                      setDemandedOutput((current) =>
                                          current === output.id
                                              ? null
                                              : current,
                                      );
                                  }
                              }
                            : undefined
                    }
                    reducedMotion={reducedMotion}
                />
            ) : null}
            {!output ? (
                <p className={styles.empty}>
                    No wallpaper outputs are available.
                </p>
            ) : still === null ? (
                <p className={styles.empty}>{noFrameMessage[state]}</p>
            ) : state === "preview-only" ? (
                <p className={styles.detail}>
                    This is a preview, not animated desktop wallpaper.
                </p>
            ) : null}
        </>
    );
}

export function HomeMirror({ outputs, ...mirror }: HomeMirrorProps) {
    const headingId = useId();
    const [selectedId, setSelectedId] = useState<string>();
    const output = outputs.find(({ id }) => id === selectedId) ?? outputs[0];

    return (
        <section className={styles.mirror} aria-labelledby={headingId}>
            <h2 id={headingId}>Wallpaper mirror</h2>
            {output && outputs.length > 1 ? (
                <SegmentedControl
                    label="Wallpaper output"
                    options={outputs.map(({ id, label }) => ({
                        value: id,
                        label,
                    }))}
                    value={output.id}
                    onValueChange={setSelectedId}
                />
            ) : output ? (
                <p className={styles.detail}>{output.label}</p>
            ) : null}
            <MirrorDisplay output={output} {...mirror} />
        </section>
    );
}
