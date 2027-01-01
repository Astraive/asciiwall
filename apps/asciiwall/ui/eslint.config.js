import js from "@eslint/js";
import { defineConfig, globalIgnores } from "eslint/config";
import jsxA11y from "eslint-plugin-jsx-a11y";
import reactHooks from "eslint-plugin-react-hooks";
import globals from "globals";
import tseslint from "typescript-eslint";

export default defineConfig([
    globalIgnores(["dist/", "snapshots/"]),
    js.configs.recommended,
    {
        files: ["**/*.{ts,tsx}"],
        extends: [
            tseslint.configs.recommended,
            reactHooks.configs.flat.recommended,
        ],
    },
    {
        files: ["**/*.tsx"],
        extends: [jsxA11y.flatConfigs.recommended],
    },
    {
        files: ["src/**/*.{ts,tsx}"],
        languageOptions: { globals: globals.browser },
    },
    {
        files: ["eslint.config.js", "vite.config.ts", "scripts/**/*.{js,mjs}"],
        languageOptions: { globals: globals.node },
    },
]);
