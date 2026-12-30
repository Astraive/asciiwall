import { useState } from "react";
import { AsciiCanvas } from "./AsciiCanvas";
import {
    Checkbox,
    Chip,
    Combobox,
    FilterBar,
    RadioGroup,
    SegmentedControl,
    Select,
    Switch,
    Tabs,
} from "./ChoiceFields";
import { DisplayMap, type Display } from "./DisplayMap";
import {
    Banner,
    ConfirmDialog,
    Dialog,
    EmptyState,
    ErrorState,
    ProgressBar,
    Sheet,
    Skeleton,
    Stepper,
    Toast,
} from "./Feedback";
import {
    ColorField,
    GlyphPicker,
    NumberField,
    SearchField,
    Slider,
    TextField,
} from "./Fields";
import {
    Button,
    Card,
    IconButton,
    Kbd,
    MediaCard,
    ProvenanceRow,
    StatusPill,
    Tooltip,
} from "./Primitives";
import frame from "./fixtures/pulse-grid.json";
import styles from "./Gallery.module.css";

const choices = [
    { value: "balanced", label: "Balanced" },
    { value: "quiet", label: "Quiet" },
    { value: "performance", label: "Performance" },
];
const glyphs = [
    { id: "light", label: "Light", glyphs: " .:-", density: "20%" },
    { id: "mixed", label: "Mixed", glyphs: " .:-+*#%@", density: "50%" },
    { id: "dense", label: "Dense", glyphs: "*#%@", density: "80%" },
];
const colors = [
    { label: "Amber", value: "#FFB547" },
    { label: "Sky", value: "#7CC4FF" },
    { label: "Rose", value: "#FF7A6E" },
];
const displays: Display[] = [
    {
        id: "desk",
        label: "Main display",
        status: "Live",
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    },
    {
        id: "portrait",
        label: "Portrait display",
        status: "Paused",
        x: 1920,
        y: -480,
        width: 1080,
        height: 1920,
    },
];
const tabs = [
    {
        value: "details",
        label: "Details",
        panel: <p>Engine output at frame 30.</p>,
    },
    {
        value: "rights",
        label: "Rights",
        panel: <p>Built-in test scene and synthetic glyph table.</p>,
    },
];
const filters = [
    { value: "built-in", label: "Built-in" },
    { value: "installed", label: "Installed" },
];

function PreviewDemo() {
    return (
        <section aria-labelledby="gallery-preview" className={styles.panel}>
            <h2 id="gallery-preview">Engine preview</h2>
            <MediaCard
                title="Pulse"
                meta="40 × 20 cells · frame 30"
                badges={<StatusPill state="preview-only" />}
                thumbnail={
                    <AsciiCanvas label="Pulse engine fixture" frame={frame} />
                }
            />
        </section>
    );
}

function FieldsDemo() {
    const [amount, setAmount] = useState(30);
    const [text, setText] = useState("Pulse");
    const [search, setSearch] = useState("");
    const [color, setColor] = useState("#FFB547");
    const [glyph, setGlyph] = useState("mixed");
    const numeric = {
        value: amount,
        onChange: setAmount,
        min: 1,
        max: 60,
        defaultValue: 30,
        unit: "fps",
        integer: true,
    };

    return (
        <section aria-labelledby="gallery-fields" className={styles.panel}>
            <h2 id="gallery-fields">Fields</h2>
            <NumberField label="Frame limit" {...numeric} />
            <Slider label="Preview rate" {...numeric} />
            <TextField label="Scene name" value={text} onChange={setText} />
            <SearchField
                label="Search samples"
                value={search}
                onChange={setSearch}
            />
            <ColorField
                label="Accent colour"
                value={color}
                onChange={setColor}
                presets={colors}
                contrastAgainst="#181818"
            />
            <GlyphPicker
                label="Glyph repertoire"
                value={glyph}
                onChange={setGlyph}
                options={glyphs}
            />
        </section>
    );
}

function ChoicesDemo() {
    const [motion, setMotion] = useState(true);
    const [mirror, setMirror] = useState(false);
    const [profile, setProfile] = useState<string | null>("balanced");
    const [tag, setTag] = useState(false);
    const [chosenFilters, setChosenFilters] = useState<readonly string[]>([
        "built-in",
    ]);
    const [tab, setTab] = useState<string | null>("details");
    const selection = {
        value: profile,
        options: choices,
        onValueChange: setProfile,
    };

    return (
        <section aria-labelledby="gallery-choices" className={styles.panel}>
            <h2 id="gallery-choices">Choices</h2>
            <div className={styles.row}>
                <Switch
                    label="Enable motion"
                    checked={motion}
                    onCheckedChange={setMotion}
                />
                <Checkbox
                    label="Match displays"
                    checked={mirror}
                    onCheckedChange={setMirror}
                />
            </div>
            <RadioGroup label="Power profile" {...selection} />
            <SegmentedControl label="Preview profile" {...selection} />
            <Select label="Saved profile" {...selection} />
            <Combobox label="Find a profile" {...selection} />
            <FilterBar
                label="Scene filters"
                options={filters}
                value={chosenFilters}
                onValueChange={setChosenFilters}
            />
            <div>
                <Chip
                    label="Favourites"
                    pressed={tag}
                    onPressedChange={setTag}
                />
            </div>
            <Tabs
                label="Scene information"
                options={tabs}
                value={tab}
                onValueChange={setTab}
            />
        </section>
    );
}

function FeedbackDemo() {
    const [modal, setModal] = useState<"dialog" | "confirm" | "sheet" | null>(
        null,
    );
    const [message, setMessage] = useState("");
    const [progress, setProgress] = useState(2);
    const [display, setDisplay] = useState("desk");
    const close = () => setModal(null);

    return (
        <>
            <section aria-labelledby="gallery-actions" className={styles.panel}>
                <h2 id="gallery-actions">Actions and feedback</h2>
                <div className={styles.row}>
                    <Button
                        variant="primary"
                        onClick={() => setModal("dialog")}
                    >
                        Open dialog
                    </Button>
                    <Button
                        variant="secondary"
                        onClick={() => setModal("sheet")}
                    >
                        Open sheet
                    </Button>
                    <Button
                        variant="danger"
                        onClick={() => setModal("confirm")}
                    >
                        Reset demo
                    </Button>
                    <Tooltip content="Move to the next phase">
                        <Button
                            variant="ghost"
                            onClick={() =>
                                setProgress((current) => (current % 3) + 1)
                            }
                        >
                            Next phase
                        </Button>
                    </Tooltip>
                    <IconButton
                        label="Show example notification"
                        icon={<span aria-hidden="true">i</span>}
                        onClick={() => setMessage("Sample notification.")}
                    />
                </div>
                <p>
                    Focus gallery search with <Kbd>/</Kbd>.
                </p>
                <Stepper
                    label="Package import"
                    steps={["Review", "Verify", "Install"]}
                    currentStep={progress}
                />
                <ProgressBar label="Files received" max={3} value={progress} />
                <Toast
                    message={message}
                    action={
                        message
                            ? {
                                  label: "Dismiss",
                                  onClick: () => setMessage(""),
                              }
                            : undefined
                    }
                />
                <Dialog
                    open={modal === "dialog"}
                    onClose={close}
                    title="Preview details"
                    description="Rendered by the shared ScenePlayer."
                />
                <Sheet
                    open={modal === "sheet"}
                    onClose={close}
                    title="Preview options"
                    description="Demo controls do not change wallpaper."
                />
                <ConfirmDialog
                    open={modal === "confirm"}
                    onClose={close}
                    title="Reset example progress?"
                    description="This only affects the component gallery."
                    confirmLabel="Reset progress"
                    variant="danger"
                    onConfirm={() => {
                        setProgress(1);
                        setMessage("Example progress reset.");
                    }}
                />
            </section>
            <section aria-labelledby="gallery-states" className={styles.panel}>
                <h2 id="gallery-states">Status and displays</h2>
                <div className={styles.row}>
                    <StatusPill state="live" />
                    <StatusPill state="paused" />
                    <StatusPill state="preview-only" />
                    <StatusPill state="static-fallback" />
                    <StatusPill state="stopped" />
                </div>
                <DisplayMap
                    label="Example display arrangement"
                    displays={displays}
                    value={display}
                    onChange={setDisplay}
                />
                <p>
                    Selected: {displays.find(({ id }) => id === display)?.label}
                </p>
                <Banner
                    title="Network disabled"
                    description="Installed scenes remain available offline."
                />
                <Card>
                    <ProvenanceRow
                        requested="60 fps"
                        effective="30 fps"
                        source="Power policy"
                        reason="Balanced profile"
                    />
                </Card>
                <EmptyState
                    title="No saved variants"
                    action={{
                        label: "Show example",
                        onClick: () => setModal("dialog"),
                    }}
                />
                <ErrorState
                    title="Example package unavailable"
                    action={{
                        label: "Try again",
                        onClick: () => setMessage("Retry completed."),
                    }}
                />
                <Skeleton label="Loading sample thumbnails" />
            </section>
        </>
    );
}

export function Gallery() {
    return (
        <div className={styles.gallery}>
            <div className={styles.column}>
                <PreviewDemo />
                <FeedbackDemo />
            </div>
            <div className={styles.column}>
                <FieldsDemo />
                <ChoicesDemo />
            </div>
        </div>
    );
}
