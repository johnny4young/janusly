/**
 * Static-file tests for the cold-load polish bundle.
 *
 * Two contracts pinned here:
 *
 * (1) `index.html` MUST NOT load external styles or fonts. Production CSP
 *     intentionally allows styles and fonts from self only; keeping a remote
 *     font link here produces a blocked request and a console error on every
 *     cold load. The bundled faces ship from `src/assets` without a preload, and
 *     the CSS font stacks provide the fallback while it swaps in.
 *
 * (2) The ordered CSS modules imported by `index.css` MUST contain a universal
 *     `@media (prefers-reduced-motion: reduce)` block with `!important` on
 *     both `animation-duration` and `transition-duration`. Without
 *     `!important` the universal selector `*` loses specificity battles
 *     against every class-scoped rule and the motion-off becomes a no-op.
 *
 * Both tests use `readFileSync` with URLs resolved against `import.meta.url`
 * so they survive any vitest cwd posture.
 */

import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { dirname, relative, resolve } from "node:path";
import { describe, expect, it } from "vitest";

// pnpm runs the package's `test` script with cwd = web, which is also
// vitest's default `root`. Reading from the package root is the most portable
// way to find these files — `import.meta.url` lives behind Vite's transform
// and resolves to a non-file URL under vitest, so file-URL helpers throw.
const PACKAGE_ROOT = process.cwd();
const indexHtml = readFileSync(resolve(PACKAGE_ROOT, "index.html"), "utf8");
const indexCssPath = resolve(PACKAGE_ROOT, "src/index.css");
const indexCss = readFileSync(indexCssPath, "utf8");
const expectedLocalCssImports = [
  "./styles/foundations.css",
  "./styles/control-plane.css",
  "./styles/navigation.css",
  "./styles/workflow.css",
  "./styles/platform.css",
  "./styles/ui-system.css",
  "./styles/accessibility.css",
];
const deferredCanvasCssImport = "../styles/canvas.css";
const localCssImports = [...indexCss.matchAll(/@import\s+"([^"]+\.css)"/g)]
  .map((match) => match[1])
  .filter((importPath) => importPath.startsWith("./"));
const cssBundleSource = [
  indexCss,
  ...readdirSync(resolve(PACKAGE_ROOT, "src/styles"))
    .filter((name) => name.endsWith(".css"))
    .map((name) =>
      readFileSync(resolve(PACKAGE_ROOT, "src/styles", name), "utf8"),
    ),
];
const joinedCssBundleSource = cssBundleSource.join("\n");

function listSourceFiles(dir: string): string[] {
  return readdirSync(dir)
    .flatMap((name) => {
      const fullPath = resolve(dir, name);
      if (statSync(fullPath).isDirectory()) return listSourceFiles(fullPath);
      return /\.(css|ts|tsx)$/.test(name) ? [fullPath] : [];
    });
}

describe("production font boundary", () => {
  it("keeps the document free of external font and stylesheet dependencies", () => {
    expect(indexHtml).not.toMatch(/fonts\.(?:googleapis|gstatic)\.com/);
    expect(indexHtml).not.toMatch(/<link\b[^>]*\b(?:href|src)="https?:\/\//);
  });

  it("self-hosts the three bundled faces, hashed from src and swapped in without a preload", () => {
    const faces = [...joinedCssBundleSource.matchAll(/@font-face\s*\{([^}]+)\}/g)].map((match) => match[1]!);
    expect(faces.map((face) => face.match(/font-family: "([^"]+)";/)?.[1])).toEqual([
      "Inter Tight",
      "JetBrains Mono",
      "Fraunces Numerals",
    ]);
    const [inter, mono, numerals] = faces as [string, string, string];
    const latinRange =
      "unicode-range: U+0020-007E, U+00A0-00FF, U+2013-2014, U+2018-2019, U+201C-201D, U+2022, U+2026, U+20AC, U+2212;";
    expect(inter).toContain("font-weight: 400 800;");
    expect(inter).toContain('src: url("../assets/fonts/inter-tight-latin-wght.woff2") format("woff2");');
    expect(inter).toContain(latinRange);
    expect(mono).toContain("font-weight: 500 700;");
    expect(mono).toContain('src: url("../assets/fonts/jetbrains-mono-latin-wght.woff2") format("woff2");');
    expect(mono).toContain(latinRange);
    expect(numerals).toContain("font-weight: 600;");
    expect(numerals).toContain('src: url("../assets/fonts/fraunces-numerals-600.woff2") format("woff2");');
    expect(numerals).toContain("unicode-range: U+0020, U+0024-0025, U+002C, U+002E, U+0030-003A;");
    for (const face of faces) expect(face).toContain("font-display: swap;");
    for (const file of [
      "inter-tight-latin-wght.woff2",
      "OFL.txt",
      "jetbrains-mono-latin-wght.woff2",
      "OFL-jetbrains-mono.txt",
      "fraunces-numerals-600.woff2",
      "OFL-fraunces.txt",
    ]) {
      expect(existsSync(resolve(PACKAGE_ROOT, "src/assets/fonts", file)), file).toBe(true);
    }
    const notices = readFileSync(resolve(PACKAGE_ROOT, "../THIRD-PARTY-NOTICES.md"), "utf8");
    for (const family of ["Inter Tight", "JetBrains Mono", "Fraunces"]) expect(notices).toContain(`| ${family} |`);
    expect(existsSync(resolve(PACKAGE_ROOT, "public/fonts"))).toBe(false);
    expect(indexHtml).not.toMatch(/rel="preload"/);
  });

  it("retains local system font fallbacks", () => {
    expect(joinedCssBundleSource).toContain('--font-sans: "Inter Tight", "Avenir Next", "Inter", "Segoe UI", system-ui');
    expect(joinedCssBundleSource).toContain('--font-mono: "JetBrains Mono", "SF Mono", "Menlo", monospace');
  });
});

describe("CSS module graph", () => {
  it("pins the complete load-bearing import order", () => {
    expect(localCssImports).toEqual(expectedLocalCssImports);
  });

  it("keeps shared CSS eager and canvas CSS behind the canvas boundary", () => {
    const styleModulePaths = readdirSync(resolve(PACKAGE_ROOT, "src/styles"))
      .filter((name) => name.endsWith(".css"))
      .map((name) => `./styles/${name}`)
      .sort();
    expect([...localCssImports, "./styles/canvas.css"].sort()).toEqual(styleModulePaths);
    expect(new Set(localCssImports).size).toBe(localCssImports.length);
    for (const importPath of localCssImports) {
      const source = readFileSync(resolve(dirname(indexCssPath), importPath), "utf8");
      expect(source, `${importPath} must not hide nested CSS imports`).not.toMatch(/@import\s+/);
    }
    const canvasSource = readFileSync(
      resolve(PACKAGE_ROOT, "src/components/CanvasWorkspace.tsx"),
      "utf8",
    );
    expect(canvasSource).toContain(`import '${deferredCanvasCssImport}'`);
  });
});

describe("universal reduced-motion rule", () => {
  it("CSS contains the universal @media block with !important on durations", () => {
    // Match the section 24 universal block specifically — three-comma selector
    // `*, *::before, *::after` inside `@media (prefers-reduced-motion: reduce)`.
    const block = joinedCssBundleSource.match(
      /@media\s+\(prefers-reduced-motion:\s*reduce\)\s*\{\s*\*,\s*\*::before,\s*\*::after\s*\{([^}]+)\}/,
    );
    expect(block, "expected universal reduced-motion block in the ordered CSS modules").not.toBeNull();
    const body = block![1];
    expect(body).toMatch(/animation-duration:\s*0\.01ms\s*!important/);
    expect(body).toMatch(/transition-duration:\s*0\.01ms\s*!important/);
  });

  it("preserves at least one scoped @media (prefers-reduced-motion) block", () => {
    // Defensive: ensures the universal block is additive, not a replacement
    // for the component-scoped blocks that override with `animation: none`.
    const matches = joinedCssBundleSource.match(/@media\s+\(prefers-reduced-motion:\s*reduce\)/g);
    expect(matches?.length ?? 0).toBeGreaterThanOrEqual(2);
  });
});

describe("design token aliases", () => {
  it("defines every Janusly CSS custom property used by web source files", () => {
    const defined = new Set(
      [...joinedCssBundleSource.matchAll(/--([A-Za-z0-9_-]+)\s*:/g)].map((match) => `--${match[1]}`),
    );
    const missing = new Map<string, Set<string>>();

    for (const file of listSourceFiles(resolve(PACKAGE_ROOT, "src"))) {
      const source = readFileSync(file, "utf8");
      for (const match of source.matchAll(/var\((--we-[A-Za-z0-9_-]+)/g)) {
        const token = match[1];
        if (defined.has(token)) continue;
        const relativePath = relative(PACKAGE_ROOT, file);
        const files = missing.get(token) ?? new Set<string>();
        files.add(relativePath);
        missing.set(token, files);
      }
    }

    expect(
      [...missing.entries()].map(([token, files]) => `${token}: ${[...files].join(", ")}`),
    ).toEqual([]);
  });
});
