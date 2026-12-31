import {
    useCallback,
    useEffect,
    useRef,
    useState,
    useSyncExternalStore,
    type ComponentType,
    type ReactNode,
} from "react";
import asciiwallMark from "../../../../assets/branding/asciiwall-mark.png";
import styles from "./App.module.css";

export interface DaemonStatus {
    state:
        | "live"
        | "paused"
        | "stopped"
        | "preview-only"
        | "static-fallback"
        | "unavailable"
        | "disconnected";
    detail: string;
}

export interface DaemonClient {
    status(): Promise<DaemonStatus>;
    start(): Promise<void>;
    setPaused(paused: boolean): Promise<void>;
}

const iconPaths = {
    home: "M3 10.5 12 3l9 7.5V21h-6v-7H9v7H3z",
    library: "M4 5h5v15H4zM9 5h5v15H9zm6 1 4-1 4 14-4 1z",
    scenes: "M3 5h18v14H3z M3 16l5-5 4 4 3-3 6 6 M16 9h.01",
    customize: "M4 7h6m4 0h6M4 17h10m4 0h2M10 4v6m4 4v6",
    transitions: "M3 7h17m-4-4 4 4-4 4M21 17H4m4-4-4 4 4 4",
    templates: "M4 4h6v6H4zm10 0h6v6h-6zM4 14h6v6H4zm13 0v6m-3-3h6",
    displays: "M3 5h18v12H3zM12 17v4m-4 0h8",
    settings:
        "M9 4h6l1 3 3 1 2 4-2 4-3 1-1 3H9l-1-3-3-1-2-4 2-4 3-1z M15 12a3 3 0 1 1-6 0 3 3 0 0 1 6 0z",
    about: "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0zM12 11v5m0-8h.01",
    search: "M17 10a7 7 0 1 1-14 0 7 7 0 0 1 14 0zm-2 5 6 6",
    clear: "m6 6 12 12M18 6 6 18",
    play: "m8 5 12 7-12 7z",
    pause: "M9 5v14m6-14v14",
    stopped: "M6 6h12v12H6z",
    live: "M2 12h5l3-7 4 14 3-7h5",
    error: "M12 3 2 20h20zM12 9v4m0 3h.01",
    refresh:
        "M20 7v5h-5M4 17v-5h5m-4-3a8 8 0 0 1 13-3l2 3M4 15l2 3a8 8 0 0 0 13-3",
} as const;

type IconName = keyof typeof iconPaths;
const navigation = [
    {
        label: "Wallpaper",
        items: [
            {
                id: "home",
                title: "Home",
                description: "See and control your wallpaper.",
            },
            {
                id: "library",
                title: "Library",
                description: "Find and manage wallpaper packages.",
            },
            {
                id: "scenes",
                title: "Scenes",
                description: "Browse built-in and installed scenes.",
            },
        ],
    },
    {
        label: "Make it yours",
        items: [
            {
                id: "customize",
                title: "Customize",
                description: "Adjust motion, density, glyphs, and colours.",
            },
            {
                id: "transitions",
                title: "Transitions & Playlists",
                description: "Choose how and when scenes change.",
            },
            {
                id: "templates",
                title: "Templates / Create",
                description: "Create scene variants from starter templates.",
            },
        ],
    },
    {
        label: "System",
        items: [
            {
                id: "displays",
                title: "Displays",
                description:
                    "Manage wallpaper assignments across your displays.",
            },
            {
                id: "settings",
                title: "Settings",
                description: "Manage app and wallpaper preferences.",
            },
            {
                id: "about",
                title: "About",
                description:
                    "Find version, licence, and diagnostics information.",
            },
        ],
    },
] as const;

const groups = navigation.map(({ label, items }, groupIndex) => ({
    label,
    items: items.map((item, index) => ({
        ...item,
        group: label,
        shortcut: groupIndex * 3 + index + 1,
    })),
}));
const routes = groups.flatMap(({ items }) => items);
const homeRoute = routes[0]!;
const statusRefreshMs = 5000;
const statusPresentation = {
    live: { label: "Live", icon: "live", tone: "success" },
    paused: { label: "Paused", icon: "pause", tone: "warning" },
    stopped: { label: "Stopped", icon: "stopped", tone: "neutral" },
    "preview-only": { label: "Preview only", icon: "scenes", tone: "info" },
    "static-fallback": {
        label: "Static fallback",
        icon: "scenes",
        tone: "warning",
    },
    unavailable: { label: "Unavailable", icon: "error", tone: "danger" },
    disconnected: { label: "Disconnected", icon: "error", tone: "danger" },
    failure: { label: "Status check failed", icon: "error", tone: "danger" },
    checking: { label: "Checking status", icon: "refresh", tone: "neutral" },
} as const satisfies Record<
    string,
    { label: string; icon: IconName; tone: string }
>;

const actions = {
    start: {
        label: "Start wallpaper",
        pending: "Starting wallpaper…",
        icon: "play",
    },
    pause: {
        label: "Pause wallpaper",
        pending: "Pausing wallpaper…",
        icon: "pause",
    },
    resume: {
        label: "Resume wallpaper",
        pending: "Resuming wallpaper…",
        icon: "play",
    },
} as const;

type WallpaperAction = keyof typeof actions;
type StatusRead = DaemonStatus | { state: "checking" | "failure" };

function Icon({ name }: { name: IconName }) {
    return (
        <svg
            aria-hidden="true"
            focusable="false"
            width="20"
            height="20"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.7"
            strokeLinecap="round"
            strokeLinejoin="round"
        >
            <path d={iconPaths[name]} />
        </svg>
    );
}

function subscribeToHashChange(onChange: () => void) {
    window.addEventListener("hashchange", onChange);
    return () => window.removeEventListener("hashchange", onChange);
}

function readHash() {
    return window.location.hash;
}

function useWallpaper(daemon: DaemonClient) {
    const [status, setStatus] = useState<StatusRead>({ state: "checking" });
    const [pending, setPending] = useState<WallpaperAction | null>(null);
    const [actionError, setActionError] = useState<string | null>(null);
    const reading = useRef<Promise<void> | null>(null);
    const mutating = useRef(false);

    const refresh = useCallback(() => {
        if (reading.current) return reading.current;

        const request: Promise<void> = Promise.resolve().then(async () => {
            if (reading.current !== request) return;
            try {
                const result = await daemon.status();
                if (reading.current === request) setStatus(result);
            } catch {
                if (reading.current === request)
                    setStatus({ state: "failure" });
            } finally {
                if (reading.current === request) reading.current = null;
            }
        });
        reading.current = request;
        return request;
    }, [daemon]);

    useEffect(() => {
        let interval: number | undefined;
        const poll = () => {
            if (!mutating.current) void refresh();
        };
        const updatePolling = () => {
            window.clearInterval(interval);
            if (!document.hidden) {
                poll();
                interval = window.setInterval(poll, statusRefreshMs);
            }
        };

        void refresh();
        updatePolling();
        document.addEventListener("visibilitychange", updatePolling);
        return () => {
            document.removeEventListener("visibilitychange", updatePolling);
            window.clearInterval(interval);
            reading.current = null;
        };
    }, [refresh]);

    async function act(action: WallpaperAction) {
        if (mutating.current) return;
        mutating.current = true;
        setPending(action);
        setActionError(null);
        try {
            await reading.current;
            if (action === "start") await daemon.start();
            else await daemon.setPaused(action === "pause");
        } catch {
            setActionError(`Couldn’t ${actions[action].label.toLowerCase()}.`);
        } finally {
            await refresh();
            mutating.current = false;
            setPending(null);
        }
    }

    return { status, pending, actionError, refresh, act };
}

type WallpaperButtonProps = {
    action: WallpaperAction;
    pending: WallpaperAction | null;
    onAction: (action: WallpaperAction) => void;
};

function WallpaperButton({ action, pending, onAction }: WallpaperButtonProps) {
    const { label, icon, pending: progressLabel } = actions[action];
    const buttonLabel = pending === action ? progressLabel : label;
    return (
        <button
            type="button"
            className={styles.wallpaperButton}
            disabled={pending !== null}
            title={buttonLabel}
            onClick={() => onAction(action)}
        >
            <Icon name={icon} />
            <span>{buttonLabel}</span>
        </button>
    );
}

type AppProps = {
    daemon: DaemonClient;
    allowThemeOverride?: boolean;
    gallery?: ReactNode;
    HomePreview?: ComponentType<{ state: DaemonStatus["state"] }>;
};

export function App({
    daemon,
    allowThemeOverride = false,
    gallery,
    HomePreview,
}: AppProps) {
    const hash = useSyncExternalStore(subscribeToHashChange, readHash);
    const [path, query] = hash.slice(1).split("?", 2);
    const route = routes.find(({ id }) => path === `/${id}`) ?? homeRoute;
    const showGallery = path === "/gallery" && gallery != null;
    const pageId = showGallery ? "gallery" : route.id;
    const theme = allowThemeOverride
        ? new URLSearchParams(query).get("theme")
        : null;
    const suffix =
        theme === "high-contrast" || theme === "amber" ? `?theme=${theme}` : "";
    const [search, setSearch] = useState("");
    const searchRef = useRef<HTMLInputElement>(null);
    const mainRef = useRef<HTMLElement>(null);
    const previousRoute = useRef(pageId);
    const { status, pending, actionError, refresh, act } = useWallpaper(daemon);
    const statusUI = statusPresentation[status.state];
    const action =
        status.state === "stopped"
            ? "start"
            : status.state === "paused"
              ? "resume"
              : status.state === "live"
                ? "pause"
                : null;
    const term = search.trim().toLowerCase();
    const results = term
        ? routes.filter(({ title, group }) =>
              `${title} ${group}`.toLowerCase().includes(term),
          )
        : [];

    useEffect(() => {
        if (previousRoute.current !== pageId) {
            previousRoute.current = pageId;
            mainRef.current?.focus();
        }
    }, [pageId]);

    useEffect(() => {
        const onShortcut = (event: KeyboardEvent) => {
            if (
                !event.ctrlKey ||
                event.altKey ||
                event.metaKey ||
                event.shiftKey ||
                event.isComposing ||
                event.defaultPrevented ||
                document.activeElement?.closest("dialog[open]")
            ) {
                return;
            }
            if (event.key.toLowerCase() === "f") {
                event.preventDefault();
                searchRef.current?.focus();
            } else if (/^[1-9]$/.test(event.key)) {
                const next = routes[Number(event.key) - 1];
                if (!next) return;
                event.preventDefault();
                if (next.id === pageId) mainRef.current?.focus();
                else window.location.hash = `/${next.id}${suffix}`;
            }
        };
        window.addEventListener("keydown", onShortcut);
        return () => window.removeEventListener("keydown", onShortcut);
    }, [pageId, suffix]);

    return (
        <div
            className={styles.shell}
            data-theme={theme === "high-contrast" ? theme : undefined}
        >
            <a
                className={styles.skipLink}
                href="#main-content"
                onClick={(event) => {
                    event.preventDefault();
                    mainRef.current?.focus();
                }}
            >
                Skip to main content
            </a>

            <aside className={styles.sidebar}>
                <div className={styles.brand}>
                    <img src={asciiwallMark} alt="" width="32" height="32" />
                    <span className={styles.wordmark}>AsciiWall</span>
                </div>
                <nav className={styles.navigation} aria-label="Main navigation">
                    {groups.map(({ label, items }, index) => (
                        <div className={styles.navGroup} key={label}>
                            <p
                                className={styles.navLabel}
                                id={`nav-group-${index}`}
                            >
                                {label}
                            </p>
                            <ul aria-labelledby={`nav-group-${index}`}>
                                {items.map((item) => (
                                    <li key={item.id}>
                                        <a
                                            className={styles.navLink}
                                            href={`#/${item.id}${suffix}`}
                                            aria-current={
                                                item.id === pageId
                                                    ? "page"
                                                    : undefined
                                            }
                                            aria-keyshortcuts={`Control+${item.shortcut}`}
                                            title={`${item.title} (Ctrl+${item.shortcut})`}
                                        >
                                            <Icon name={item.id} />
                                            <span className={styles.navText}>
                                                {item.title}
                                            </span>
                                        </a>
                                    </li>
                                ))}
                            </ul>
                        </div>
                    ))}
                </nav>

                <div className={styles.sidebarFooter}>
                    <p className={styles.panelLabel}>Wallpaper status</p>
                    <div
                        className={styles.statusPill}
                        role="status"
                        aria-label="Wallpaper status"
                        data-tone={statusUI.tone}
                    >
                        <Icon name={statusUI.icon} />
                        <span>{statusUI.label}</span>
                    </div>
                    {action ? (
                        <WallpaperButton
                            action={action}
                            pending={pending}
                            onAction={act}
                        />
                    ) : null}
                </div>
            </aside>

            <div className={styles.workspace}>
                <header className={styles.header}>
                    <span className={styles.appLabel}>Settings app</span>
                    <span
                        className={`${styles.statusPill} ${styles.compactStatus}`}
                        data-tone={statusUI.tone}
                        aria-hidden="true"
                    >
                        <Icon name={statusUI.icon} />
                        {statusUI.label}
                    </span>
                    <div
                        className={styles.search}
                        role="search"
                        aria-label="Settings sections"
                    >
                        <label
                            className={styles.visuallyHidden}
                            htmlFor="settings-search"
                        >
                            Search settings sections
                        </label>
                        <div className={styles.searchField}>
                            <Icon name="search" />
                            <input
                                id="settings-search"
                                ref={searchRef}
                                type="search"
                                placeholder="Search settings sections"
                                value={search}
                                onChange={(event) =>
                                    setSearch(event.target.value)
                                }
                                aria-keyshortcuts="Control+F"
                            />
                            {search ? (
                                <button
                                    type="button"
                                    className={styles.clearSearch}
                                    aria-label="Clear search"
                                    onClick={() => {
                                        setSearch("");
                                        searchRef.current?.focus();
                                    }}
                                >
                                    <Icon name="clear" />
                                </button>
                            ) : (
                                <kbd aria-hidden="true">Ctrl+F</kbd>
                            )}
                        </div>
                        {term ? (
                            <div className={styles.searchResults}>
                                {results.length ? (
                                    <ul aria-label="Matching sections">
                                        {results.map((item) => (
                                            <li key={item.id}>
                                                <a
                                                    href={`#/${item.id}${suffix}`}
                                                    onClick={(event) => {
                                                        if (
                                                            event.ctrlKey ||
                                                            event.metaKey ||
                                                            event.altKey ||
                                                            event.shiftKey
                                                        ) {
                                                            return;
                                                        }
                                                        event.preventDefault();
                                                        setSearch("");
                                                        if (
                                                            pageId === item.id
                                                        ) {
                                                            mainRef.current?.focus();
                                                        } else {
                                                            window.location.hash = `/${item.id}${suffix}`;
                                                        }
                                                    }}
                                                >
                                                    <Icon name={item.id} />
                                                    <span>{item.title}</span>
                                                </a>
                                            </li>
                                        ))}
                                    </ul>
                                ) : (
                                    <p>No matching sections.</p>
                                )}
                            </div>
                        ) : null}
                        <span
                            className={styles.visuallyHidden}
                            aria-live="polite"
                        >
                            {term ? `${results.length} matching sections` : ""}
                        </span>
                    </div>
                </header>

                <main
                    id="main-content"
                    className={styles.main}
                    ref={mainRef}
                    tabIndex={-1}
                    aria-labelledby="page-title"
                >
                    <div className={styles.content} key={pageId}>
                        <div className={styles.pageHeader}>
                            <p className={styles.eyebrow}>
                                {showGallery ? "Visual testing" : route.group}
                            </p>
                            <h1 id="page-title">
                                {showGallery
                                    ? "Component gallery"
                                    : route.title}
                            </h1>
                            <p className={styles.subtitle}>
                                {showGallery
                                    ? "Interactive samples using mock settings and a real engine frame. No wallpaper changes."
                                    : route.description}
                            </p>
                        </div>

                        {actionError ? (
                            <p className={styles.actionError} role="alert">
                                {actionError} Check the current status and try
                                again.
                            </p>
                        ) : null}

                        {status.state === "stopped" ? (
                            <section
                                className={styles.banner}
                                aria-labelledby="wallpaper-not-running"
                            >
                                <Icon name="stopped" />
                                <div className={styles.bannerCopy}>
                                    <h2 id="wallpaper-not-running">
                                        Wallpaper is not running
                                    </h2>
                                    <p>
                                        Start the wallpaper to bring it back to
                                        your desktop.
                                    </p>
                                </div>
                                <WallpaperButton
                                    action="start"
                                    pending={pending}
                                    onAction={act}
                                />
                            </section>
                        ) : status.state === "failure" ||
                          status.state === "disconnected" ? (
                            <section
                                className={`${styles.banner} ${styles.errorBanner}`}
                                aria-labelledby="wallpaper-connection"
                            >
                                <Icon name="error" />
                                <div className={styles.bannerCopy}>
                                    <h2 id="wallpaper-connection">
                                        {status.state === "failure"
                                            ? "Couldn’t check wallpaper status"
                                            : "Disconnected from the wallpaper service"}
                                    </h2>
                                    <p>
                                        {status.state === "failure"
                                            ? "AsciiWall could not read the wallpaper status."
                                            : "AsciiWall can’t reach the wallpaper service."}
                                    </p>
                                </div>
                                <button
                                    type="button"
                                    className={styles.secondaryButton}
                                    onClick={() => void refresh()}
                                >
                                    <Icon name="refresh" /> Refresh status
                                </button>
                            </section>
                        ) : null}

                        {showGallery ? (
                            gallery
                        ) : route.id === "home" && HomePreview ? (
                            <HomePreview
                                state={
                                    status.state === "checking" ||
                                    status.state === "failure"
                                        ? "unavailable"
                                        : status.state
                                }
                            />
                        ) : route.id === "home" ? (
                            <section
                                className={styles.card}
                                aria-labelledby="wallpaper-overview"
                            >
                                <div className={styles.cardIcon}>
                                    <Icon name={statusUI.icon} />
                                </div>
                                <div>
                                    <h2 id="wallpaper-overview">
                                        Wallpaper overview
                                    </h2>
                                    <p className={styles.currentStatus}>
                                        {statusUI.label}
                                    </p>
                                    {"detail" in status && status.detail ? (
                                        <p className={styles.cardDetail}>
                                            {status.detail}
                                        </p>
                                    ) : null}
                                </div>
                            </section>
                        ) : (
                            <section
                                className={styles.card}
                                aria-labelledby="section-availability"
                            >
                                <div className={styles.cardIcon}>
                                    <Icon name={route.id} />
                                </div>
                                <div>
                                    <h2 id="section-availability">
                                        {route.title} isn’t available yet
                                    </h2>
                                    <p className={styles.cardDetail}>
                                        This section does not have controls in
                                        this version of AsciiWall.
                                    </p>
                                </div>
                            </section>
                        )}
                    </div>
                </main>
            </div>
        </div>
    );
}
