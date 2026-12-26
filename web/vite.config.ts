/// <reference types="vitest" />
import { execFileSync } from 'node:child_process'
import { availableParallelism } from 'node:os'
import { resolve } from 'node:path'
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
import { minify as minifyWithTerser } from 'terser'
import { compactI18nCatalogs } from './scripts/compact-i18n-plugin.mjs'
import { injectBuildStamp } from './scripts/build-stamp'
import { cssFloor } from './scripts/css-floor-plugin.mjs'
import { reactEsmFacade } from './scripts/react-esm-facade-plugin.mjs'
import { trimVendor } from './scripts/trim-vendor-plugin.mjs'
import { pruneAuthClient } from './scripts/prune-auth-client-plugin.mjs'
import { precompress } from './scripts/precompress-plugin.mjs'
import { resolveWebTestWorkerLimit } from './vitest-worker-policy.js'

/**
 * Real build stamp, computed once at config load: `<date>-<short-sha>`.
 * Replaces a hardcoded literal that went stale within weeks. Falls back to
 * "dev" outside a git checkout (e.g.
 * a tarball build) — an honest "dev" beats a confident wrong date.
 */
function buildId(): string {
  const explicit = process.env.JANUSLY_BUILD_ID?.trim()
  if (explicit) return explicit
  try {
    const sha = execFileSync('git', ['rev-parse', '--short', 'HEAD'], { encoding: 'utf8' }).trim()
    return `${new Date().toISOString().slice(0, 10)}-${sha}`
  } catch {
    return 'dev'
  }
}

const buildStamp = buildId()

const apiRoutePattern = '^/(?:v1|agent-sessions|oauth|health|auth|ai|workflows|runs|run|start|status|cancel|resume|dlq|validate|org|organizations|members|roles|credentials|mcp|recovery|auto-healing|reports|billing|usage|memory|triggers|webhooks|pagerduty|solution-packs|templates|packs|plugins|snippets|onboarding|users|eval|experiments|causal|system|prompts|audit|scim|upstream|integrations|tools|directories|browser-session|identity|sso|external-runtime|rollouts|alerts|replay)(?:/|$|\\?)'

// Modules under 1 KB that several lazy panels share. On their own each one is a
// chunk whose wrapper and cross-chunk imports weigh about as much as its code.
const SHARED_SLIVERS = [
  '/src/connections-inventory.ts',
  '/src/credential-expiry.ts',
  '/src/components/agent-actors.ts',
  '/src/components/audit-filter-bus.ts',
  '/src/lib/format-list.ts',
  '/src/lib/human-form-waiting.ts',
  '/src/lib/json-envelope-equality.ts',
  '/src/lib/recovery-item-values.ts',
  '/src/lib/relative-time.ts',
  '/src/lib/use-read.ts',
  '/src/lib/api-guards/operations/GetDlqClusters.ts',
  '/src/lib/api-guards/operations/PostAgentSessionsGatesGateIdDecide.ts',
]

export default defineConfig(({ mode }) => ({
  plugins: [
    {
      name: 'janusly-html-build-stamp',
      transformIndexHtml(html) { return injectBuildStamp(html, buildStamp) },
    },
    compactI18nCatalogs({
      canonicalPath: resolve(import.meta.dirname, 'src/i18n/locales/en/common.json'),
    }),
    reactEsmFacade(),
    trimVendor(),
    pruneAuthClient(),
    react(),
    tailwindcss(),
    cssFloor(),
    {
      name: 'janusly-terser-compression-pass',
      // This extra pass intentionally returns no source map. Keep it scoped to
      // the production build, whose sourcemaps are disabled below, so staging
      // retains Vite's complete maps for diagnostics.
      apply: (_config, environment) => (
        environment.command === 'build' && environment.mode === 'production'
      ),
      enforce: 'post',
      async renderChunk(code) {
        const result = await minifyWithTerser(code, {
          ecma: 2022,
          module: true,
          toplevel: true,
          compress: { ecma: 2022, passes: 3 },
          mangle: true,
          format: { comments: false, ecma: 2022 },
        })
        return result.code ? { code: result.code, map: null } : null
      },
    },
    precompress(),
  ],
  resolve: {
    alias: { '@': resolve(import.meta.dirname, 'src') },
  },
  server: {
    port: 5173,
    strictPort: true,
    proxy: {
      [apiRoutePattern]: {
        target: 'http://127.0.0.1:3001',
        changeOrigin: false,
      },
    },
  },
  build: {
    // Fonts stay hashed files so the eager stylesheet never carries base64 faces.
    assetsInlineLimit: (file) => (file.endsWith('.woff2') ? false : undefined),
    // Sourcemaps in dev + staging so error tracking + DX stay good; off in
    // production because inline .map files roughly double the JS bundle size
    // shipped to the browser on the first cold load. Future error-tracking
    // sidecar can flip this to 'hidden' to emit .map files without inlining.
    sourcemap: mode !== 'production',
    cssMinify: 'lightningcss',
    // Preloading is only a hint, so browsers without native support still load every chunk.
    modulePreload: { polyfill: false },
    rollupOptions: {
      output: {
        manualChunks: (id) => {
          if (
            id.endsWith('/src/i18n/catalog-keys.ts')
            || id.includes('janusly-catalog=keys')
          ) {
            return 'catalog-keys'
          }
          if (id.includes('/i18n/catalog-core-en')) {
            return 'catalog-core-en'
          }
          if (id.includes('/i18n/catalog-workspace-en')) {
            return 'catalog-workspace-en'
          }
          if (id.includes('/i18n/catalog-core-es')) {
            return 'catalog-core-es'
          }
          if (id.includes('/i18n/catalog-workspace-es')) {
            return 'catalog-workspace-es'
          }
          if (
            id.endsWith('/src/hooks/useAliveRef.ts')
            || id.endsWith('/src/hooks/useVirtualList.ts')
            || id.endsWith('/src/url.ts')
          ) {
            // Keep shared UI helpers with their bootstrap consumer instead of
            // paying for a tiny cross-chunk dependency throughout lazy panels.
            return 'app-workspace'
          }
          if (
            id.endsWith('/src/components/ValidationEvidencePill.tsx')
            || id.endsWith('/src/components/RunStreamChip.tsx')
            || id.endsWith('/src/components/WorkflowRolloutStatus.tsx')
            || id.endsWith('/src/components/recovery-dialog/playbook-scorecard.ts')
            || id.endsWith('/src/lib/recovery-metrics-model.ts')
            || id.endsWith('/src/lib/recovery-item.ts')
          ) {
            return 'recovery-ui'
          }
          if (
            id.endsWith('/src/lib/recovery-case-contract.ts')
            || id.endsWith('/src/lib/recovery-contract.ts')
            || id.endsWith('/src/lib/health-delta.ts')
            || id.endsWith('/src/lib/schema-lite.ts')
          ) {
            return 'recovery-contract'
          }
          if (
            id.endsWith('/src/App.tsx')
            || id.endsWith('/src/AppWorkspace.tsx')
            || id.includes('/src/hooks/app-command')
            || id.includes('/src/hooks/useApp')
            || id.endsWith('/src/hooks/useIdentityBootstrap.ts')
            || id.endsWith('/src/hooks/useIntegrationCommands.ts')
            || id.endsWith('/src/hooks/useRunCommands.ts')
            || id.endsWith('/src/hooks/useWorkflowCommands.ts')
            || id.endsWith('/src/lib/text-search.ts')
            || id.endsWith('/src/components/RecoveryCenterPanel.tsx')
            || id.endsWith('/src/components/RecoveryCenterView.tsx')
            // Shared by the canvas and AI Studio chunks without linking them.
            || id.endsWith('/src/components/proposal-preview.ts')
            || id.endsWith('/src/components/version-canvas.tsx')
          ) {
            return 'app-workspace'
          }
          if (
            id.endsWith('/src/components/AiStudioPanel.tsx')
            || id.includes('/src/components/ai-studio/')
            || id.endsWith('/src/components/AuthoringPanel.tsx')
            || id.endsWith('/src/components/InspectorPanel.tsx')
            || id.endsWith('/src/components/QuickConfigEditor.tsx')
            || id.endsWith('/src/components/BranchRuleEditor.tsx')
            || id.endsWith('/src/components/AuthoringProblemsPanel.tsx')
            || id.endsWith('/src/components/WorkflowIoEditor.tsx')
            || id.endsWith('/src/components/AiUsageFooter.tsx')
            || id.endsWith('/src/components/workflow-io-loader.ts')
            || id.endsWith('/src/components/version-compare-loader.ts')
            // Beside the error normalizer they call, which both recovery surfaces already load.
            || id.endsWith('/src/recovery-error-summary.ts')
            || id.endsWith('/src/components/recovery/RecoveryErrorBlock.tsx')
          ) {
            return 'authoring-workspace'
          }
          if (
            id.endsWith('/src/components/RightPanel.tsx')
            || id.endsWith('/src/components/WorkflowsDashboard.tsx')
            || id.endsWith('/src/components/WorkflowsDashboardView.tsx')
            || id.endsWith('/src/components/workflows-dashboard-model.ts')
            || id.endsWith('/src/components/WorkflowOperationsPanel.tsx')
            || id.endsWith('/src/components/input-display-label.ts')
          ) {
            return 'workflow-workspace'
          }
          if (SHARED_SLIVERS.some((path) => id.endsWith(path))) return 'app-workspace'
          if (!id.includes('node_modules')) return undefined
          // `@xyflow/*` is reached ONLY through the dynamic `CanvasWorkspace`
          // import (nothing on the boot path imports an `@xyflow` value — the
          // store registers React Flow's change-appliers lazily from that
          // chunk and `canvas-projections` uses the marker string literal), so
          // leaving it unforced lets Rolldown keep the renderer in that
          // on-demand chunk. The early return is REQUIRED so the `/react/`
          // matcher below doesn't sweep `@xyflow/react` into the eager
          // react-vendor bundle.
          if (id.includes('@xyflow/')) return undefined
          // The shell already uses this shared icon set. Co-locating it avoids
          // duplicate chunk wrappers without pulling in the lazy canvas.
          if (id.includes('lucide-react')) return 'app-workspace'
          if (id.includes('react-dom') || id.includes('/react/') || id.includes('scheduler')) return 'react-vendor'
          return undefined
        },
      },
    },
  },
  test: {
    globals: true,
    // Each file owns an environment realm and may activate several lazy Vite imports.
    // Keep file concurrency, but cap aggregate realm/import pressure so test
    // deadlines measure component behavior rather than host scheduler delay.
    fileParallelism: true,
    maxWorkers: resolveWebTestWorkerLimit(availableParallelism()),
    // jsdom cannot lay out; parsing the whole stylesheet per test file only
    // cost time. The Chromium suite keeps CSS (vitest.browser.config.ts).
    css: false,
    projects: [
      {
        extends: true,
        test: {
          name: 'node',
          environment: 'node',
          setupFiles: ['./src/test/setup-node.ts'],
          include: [
            'src/lib/**/*.test.ts',
            'src/i18n/**/*.test.ts',
            'src/tab-permissions.test.ts',
            'src/api-request-lifecycle.test.ts',
          ],
          exclude: [
            'src/lib/build-id.test.ts',
            'src/lib/invite-link.test.ts',
            'src/lib/query-cache.test.ts',
            'src/lib/route.test.ts',
            'src/**/*.browser.test.{ts,tsx}',
            'node_modules/**',
          ],
        },
      },
      {
        extends: true,
        test: {
          name: 'jsdom',
          environment: 'jsdom',
          setupFiles: ['./src/test/setup.ts'],
          include: ['src/**/*.test.{ts,tsx}'],
          exclude: [
            'src/lib/**/*.test.ts',
            'src/i18n/**/*.test.ts',
            'src/tab-permissions.test.ts',
            'src/api-request-lifecycle.test.ts',
            'src/**/*.browser.test.{ts,tsx}',
            'node_modules/**',
          ],
        },
      },
      {
        extends: true,
        test: {
          name: 'jsdom-lib',
          environment: 'jsdom',
          setupFiles: ['./src/test/setup.ts'],
          include: [
            'src/lib/build-id.test.ts',
            'src/lib/invite-link.test.ts',
            'src/lib/query-cache.test.ts',
            'src/lib/route.test.ts',
          ],
        },
      },
    ],
  },
}))
