import { defineConfig } from "vitest/config";

// Standalone config for the pure-logic unit tests. Deliberately does NOT load
// the Svelte plugin — these tests import only .ts modules. happy-dom supplies
// the browser globals a few units touch (FileReader, File, localStorage).
export default defineConfig({
  test: {
    environment: "happy-dom",
    include: ["src/**/*.test.ts"],
  },
});
