import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import axe from "axe-core";
import { createServer } from "vite";
import {
    edgeExecutable,
    homeFixtures,
    root,
    routes,
    themes,
} from "./browser-fixtures.mjs";

const loopback = "127.0.0.1";
const timeout = 10_000;

async function withTimeout(promise, action, ms = timeout) {
    let timer;
    try {
        return await Promise.race([
            promise,
            new Promise((_, reject) => {
                timer = setTimeout(
                    () => reject(new Error(`Timed out ${action}.`)),
                    ms,
                );
            }),
        ]);
    } finally {
        clearTimeout(timer);
    }
}

async function waitFor(description, condition) {
    const deadline = performance.now() + timeout;
    do {
        const result = await condition();
        if (result) return result;
        await delay(50);
    } while (performance.now() < deadline);
    throw new Error(`Timed out waiting for ${description}.`);
}

function devTools(socket) {
    let nextId = 0;
    async function send(method, params) {
        const id = ++nextId;
        const listeners = new AbortController();
        const options = { signal: listeners.signal };
        try {
            return await withTimeout(
                new Promise((resolve, reject) => {
                    socket.addEventListener(
                        "message",
                        ({ data }) => {
                            const reply = JSON.parse(data);
                            if (reply.id !== id) return;
                            if (reply.error) {
                                reject(
                                    new Error(
                                        `${method}: ${reply.error.message}`,
                                    ),
                                );
                            } else {
                                resolve(reply.result);
                            }
                        },
                        options,
                    );
                    socket.addEventListener(
                        "close",
                        () =>
                            reject(
                                new Error(
                                    `Edge disconnected during ${method}.`,
                                ),
                            ),
                        options,
                    );
                    socket.send(JSON.stringify({ id, method, params }));
                }),
                `calling ${method}`,
            );
        } finally {
            listeners.abort();
        }
    }

    async function evaluate(expression) {
        const { result, exceptionDetails } = await send("Runtime.evaluate", {
            expression,
            awaitPromise: true,
            returnByValue: true,
        });
        if (exceptionDetails) {
            throw new Error(
                exceptionDetails.exception?.description ??
                    exceptionDetails.text,
            );
        }
        return result.value;
    }

    async function pressKey(key, windowsVirtualKeyCode, text) {
        const params = { key, code: key, windowsVirtualKeyCode };
        await send("Input.dispatchKeyEvent", {
            ...params,
            type: "keyDown",
            text,
        });
        await send("Input.dispatchKeyEvent", { ...params, type: "keyUp" });
    }

    async function navigate(url) {
        const { errorText } = await send("Page.navigate", { url });
        if (errorText) throw new Error(`Edge could not navigate: ${errorText}`);
    }

    return { evaluate, navigate, pressKey };
}

async function checkDialog({ evaluate, pressKey }, label) {
    // Use the two-button confirmation so Tab must move between real controls
    // before we check what happens at the end of the modal's tab order.
    const opener = `Array.from(document.querySelectorAll('main button'))
        .find(button => button.textContent.trim() === 'Reset demo')`;
    await evaluate(`(${opener}).focus()`);
    await pressKey("Enter", 13, "\r");
    const focusedInModal = (text) =>
        evaluate(`
            document.activeElement?.closest('dialog:modal[open]') != null &&
            document.activeElement.textContent.trim() === ${JSON.stringify(text)}
        `);
    await waitFor(`${label} modal to focus Cancel`, () =>
        focusedInModal("Cancel"),
    );

    await pressKey("Tab", 9);
    assert.ok(
        await focusedInModal("Reset progress"),
        `${label}: Tab did not reach Reset progress.`,
    );
    await pressKey("Tab", 9);
    // Edge can move focus to browser chrome at this boundary (reported as
    // body), but it must never move to an element behind the open modal.
    assert.ok(
        await evaluate(`
            !!document.querySelector('dialog:modal[open]') && (
                document.activeElement === document.body ||
                document.activeElement?.closest('dialog:modal[open]') != null
            )
        `),
        `${label}: Tab escaped to the page behind the modal.`,
    );

    await pressKey("Escape", 27);
    await waitFor(`${label} Escape to close the modal and restore focus`, () =>
        evaluate(`
            !document.querySelector('dialog[open]') && document.activeElement === (${opener})
        `),
    );
    console.log(`${label}: native dialog keyboard checks passed.`);
}

async function audit({ evaluate, navigate, pressKey }, origin, initialUrl) {
    let failed = false;
    let previous = new URL(initialUrl);
    const cases = [
        ...routes.map(([route, title]) => ({ route, title, status: "Live" })),
        ...homeFixtures.map(([fixture, status]) => ({
            route: "home",
            title: "Home",
            fixture,
            status,
        })),
    ];

    for (const theme of themes) {
        for (const { route, title, fixture, status } of cases) {
            const url = new URL("/", origin);
            const params = new URLSearchParams({ theme });
            if (fixture) {
                // The mock entry chooses its service fixture at startup.
                // A distinct document URL reloads it without mutating app state.
                url.searchParams.set("fixture", fixture);
                params.set("state", fixture);
            }
            url.hash = `/${route}?${params}`;
            if (url.search !== previous.search) {
                await navigate(url.href);
            } else if (url.hash !== previous.hash) {
                await evaluate(`location.hash = ${JSON.stringify(url.hash)}`);
            }
            previous = url;
            const label = `${theme}/${route}${fixture ? `/${fixture}` : ""}`;
            await waitFor(`${label} to render and settle`, () =>
                evaluate(`
                (() => {
                    const heading = document.querySelector('main h1');
                    const shell = heading?.closest('#root > *');
                    const current = document.querySelector('nav [aria-current="page"]');
                    const activeLink = ${route === "gallery"} ? current == null :
                        current?.hash.split('?')[0] === ${JSON.stringify(`#/${route}`)};
                    const shellBackground = shell && getComputedStyle(shell).getPropertyValue('--color-bg');
                    const baseBackground = document.documentElement &&
                        getComputedStyle(document.documentElement).getPropertyValue('--color-bg');
                    return location.href === ${JSON.stringify(url.href)} &&
                        document.readyState === 'complete' &&
                        document.fonts.status === 'loaded' &&
                        heading?.textContent === ${JSON.stringify(title)} &&
                        activeLink &&
                        (shell?.getAttribute('data-theme') ?? 'amber') === ${JSON.stringify(theme)} &&
                        !!baseBackground && !!shellBackground &&
                        (shellBackground === baseBackground) === ${theme === "amber"} &&
                        document.querySelector('[role="status"][aria-label="Wallpaper status"]')?.textContent.trim() === ${JSON.stringify(status)} &&
                        (!${fixture === "two-displays"} ||
                            !!document.querySelector('main input[type="radio"][value="mock-portrait"]')) &&
                        !document.getAnimations().some(animation =>
                            Number.isFinite(animation.effect?.getComputedTiming().endTime) &&
                            (animation.pending || !['finished', 'idle'].includes(animation.playState))
                        );
                })()
            `),
            );
            if (!(await evaluate(`typeof axe !== 'undefined'`))) {
                await evaluate(`${axe.source}\n;true`);
            }
            // Run axe's full document scan with the default rules, including
            // color-contrast. Only send the actionable findings back over CDP.
            const violations =
                await evaluate(`axe.run().then(({ violations }) =>
                violations.map(({ id, nodes }) => ({
                    id,
                    nodes: nodes.map(({ target, failureSummary }) => ({ target, failureSummary })),
                }))
            )`);
            console.log(`${label}: ${violations.length} axe violation(s).`);
            for (const { id, nodes } of violations) {
                failed = true;
                for (const { target, failureSummary } of nodes) {
                    console.error(
                        `${label}: ${id} at ${target.join(" > ")}\n${failureSummary}`,
                    );
                }
            }
            if (route === "gallery") {
                await checkDialog({ evaluate, pressKey }, label);
            }
        }
    }
    if (failed) process.exitCode = 1;
}

async function runEdge(bin, profile, origin) {
    const initialUrl = `${origin}/#/${routes[0][0]}?theme=${themes[0]}`;
    const edge = spawn(
        bin,
        [
            "--headless=new",
            "--no-first-run",
            "--disable-background-networking",
            `--remote-debugging-address=${loopback}`,
            "--remote-debugging-port=0",
            "--window-size=1280,800",
            "--force-device-scale-factor=1",
            `--user-data-dir=${profile}`,
            initialUrl,
        ],
        { stdio: "ignore", windowsHide: true },
    );
    let edgeError;
    edge.once("error", (error) => {
        edgeError = error;
    });
    const closed = new Promise((resolve) => {
        edge.once("close", (code, signal) => {
            edgeError ??= new Error(`Edge exited (${signal ?? code}).`);
            resolve();
        });
    });
    let socket;
    try {
        const port = await waitFor("Edge's debugging port", async () => {
            if (edgeError) throw edgeError;
            try {
                const contents = await readFile(
                    join(profile, "DevToolsActivePort"),
                    "utf8",
                );
                return /^(\d+)\r?\n\/devtools\/browser\//.exec(contents)?.[1];
            } catch (error) {
                if (error.code !== "ENOENT") throw error;
                return false;
            }
        });
        const target = await waitFor("the mock settings tab", async () => {
            if (edgeError) throw edgeError;
            const response = await fetch(
                `http://${loopback}:${port}/json/list`,
                {
                    signal: AbortSignal.timeout(timeout),
                },
            );
            if (!response.ok) {
                throw new Error(`Edge tab discovery: HTTP ${response.status}.`);
            }
            const tabs = await response.json();
            return tabs.find(
                ({ type, url }) => type === "page" && url === initialUrl,
            );
        });
        socket = new WebSocket(
            `ws://${loopback}:${port}/devtools/page/${target.id}`,
        );
        await withTimeout(
            new Promise((resolve, reject) => {
                socket.addEventListener("open", resolve, { once: true });
                socket.addEventListener(
                    "error",
                    () =>
                        reject(
                            new Error("Could not connect to Edge DevTools."),
                        ),
                    { once: true },
                );
            }),
            "connecting to Edge DevTools",
        );
        await audit(devTools(socket), origin, initialUrl);
    } finally {
        try {
            if (socket?.readyState === WebSocket.OPEN) {
                socket.send(JSON.stringify({ id: 0, method: "Browser.close" }));
                await Promise.race([
                    closed,
                    delay(1_500, undefined, { ref: false }),
                ]);
            }
        } finally {
            socket?.close();
            if (!edgeError) edge.kill("SIGKILL");
            await withTimeout(closed, "stopping Edge");
        }
    }
}

const bin = await edgeExecutable();
const scratch = await mkdtemp(join(tmpdir(), "asciiwall-browser-check-"));
try {
    const server = await createServer({
        root,
        mode: "mock",
        // Keep config loading and dependency optimization off the worktree.
        configLoader: "runner",
        cacheDir: join(scratch, "vite"),
        server: { host: loopback, port: 0, watch: null, hmr: false },
    });
    try {
        await withTimeout(server.listen(), "starting the mock Vite server");
        const address = server.httpServer?.address();
        if (
            !address ||
            typeof address === "string" ||
            address.address !== loopback
        ) {
            throw new Error("Vite did not start on loopback.");
        }
        await runEdge(
            bin,
            join(scratch, "edge"),
            `http://${loopback}:${address.port}`,
        );
    } finally {
        await withTimeout(server.close(), "stopping the mock Vite server");
    }
} finally {
    await rm(scratch, {
        recursive: true,
        force: true,
        maxRetries: 10,
        retryDelay: 100,
    });
}
