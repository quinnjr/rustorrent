#!/usr/bin/env node
/**
 * Build script for rustorrent web assets.
 *
 * 1. Bundle TypeScript sources with esbuild → single JS string.
 * 2. Read index.template.html.
 * 3. Replace the `<!-- {{INLINE_SCRIPT}} -->` marker with a <script> block.
 * 4. Write the final index.html.
 */

import { readFile, writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import * as esbuild from "esbuild";

const __dirname = dirname(fileURLToPath(import.meta.url));
const ENTRY = resolve(__dirname, "src/main.ts");
const TEMPLATE = resolve(__dirname, "index.template.html");
const OUTPUT = resolve(__dirname, "index.html");
const PLACEHOLDER = "<!-- {{INLINE_SCRIPT}} -->";

const isWatch = process.argv.includes("--watch");

async function build() {
  // Bundle TS → JS string (no file output)
  const result = await esbuild.build({
    entryPoints: [ENTRY],
    bundle: true,
    write: false,
    format: "iife",
    target: "es2020",
    minify: !isWatch,
    sourcemap: false,
    charset: "utf8",
    logLevel: "info",
  });

  const js = result.outputFiles[0].text;

  // Read template
  const template = await readFile(TEMPLATE, "utf-8");

  if (!template.includes(PLACEHOLDER)) {
    console.error(`ERROR: Placeholder "${PLACEHOLDER}" not found in template`);
    process.exit(1);
  }

  // Inline
  const html = template.replace(PLACEHOLDER, `<script>\n${js}</script>`);
  await writeFile(OUTPUT, html, "utf-8");

  const sizeKb = (Buffer.byteLength(html, "utf-8") / 1024).toFixed(1);
  console.log(`✓ index.html written (${sizeKb} KB)`);
}

if (isWatch) {
  // Rebuild on file change using esbuild's watch-like approach:
  // We use a simple polling approach via esbuild context.
  const ctx = await esbuild.context({
    entryPoints: [ENTRY],
    bundle: true,
    write: false,
    format: "iife",
    target: "es2020",
    minify: false,
    sourcemap: false,
    charset: "utf8",
    logLevel: "info",
    plugins: [
      {
        name: "inline-html",
        setup(build) {
          build.onEnd(async (result) => {
            if (result.errors.length > 0) return;
            try {
              const js = result.outputFiles?.[0]?.text;
              if (!js) return;
              const template = await readFile(TEMPLATE, "utf-8");
              const html = template.replace(
                PLACEHOLDER,
                `<script>\n${js}</script>`,
              );
              await writeFile(OUTPUT, html, "utf-8");
              const sizeKb = (Buffer.byteLength(html, "utf-8") / 1024).toFixed(
                1,
              );
              console.log(`✓ index.html written (${sizeKb} KB)`);
            } catch (e) {
              console.error("Failed to inline:", e);
            }
          });
        },
      },
    ],
  });
  await ctx.watch();
  console.log("Watching for changes...");
} else {
  await build();
}
