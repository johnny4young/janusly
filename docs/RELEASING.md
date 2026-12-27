# Releasing Janusly

How to prepare and cut a Janusly release without relying on memory. Janusly has
two release surfaces that ship independently:

| Surface | What ships | Where it goes |
|---|---|---|
| Product | One `janusly` executable inside a non-root multi-arch OCI image (`linux/amd64`, `linux/arm64`) | `ghcr.io/johnny4young/janusly` via `.github/workflows/release.yml` (on `v*.*.*` tags or manual dispatch); no hosted environment yet |
| Marketing site | `website/` (Astro, standalone npm package) | Cloudflare Pages project `janusly-web` (janusly.app) |

The product has never had a formal release: there are no Git tags, no GitHub
Releases, no version number and no deploy target. Everything the repository can
do today is listed first; what a first formal release still needs is listed in
[Not set up yet](#not-set-up-yet) as decisions for the owner. Do not invent the
missing pieces while following this document.

## What exists today

### Product build identity

The product is identified by its exact Git commit and tree, not by a version
string. `make build`, `make artifact` and `make supply-chain` refuse a dirty
checkout, inject both IDs, and the executable reports them:

```bash
./artifacts/janusly provenance                   # from make artifact
docker run --rm <image> provenance               # from make build
```

`JANUSLY_ENV=production` refuses to boot a binary without verified provenance,
so an image built outside these targets cannot serve production.
`web/package.json` carries `0.0.1`; it is a private package field, not a
product version.

### Product artifacts

| Command | Output |
|---|---|
| `make artifact` | `artifacts/janusly` and `artifacts/manifest.json` (commit, tree, platform, toolchain, size, SHA-256) |
| `make build IMAGE=janusly:<tag>` | Local OCI image labeled with commit and tree |
| `make supply-chain IMAGE=janusly:<tag>` | `artifacts/supply-chain/`: saved image, BuildKit provenance, SPDX 2.3 SBOM, `SHA256SUMS`; unsigned |

The CI **Artifact** job runs the same steps on every product-changing push to
`main` once **CI gate** passes, and uploads them as the workflow artifact
`janusly-<sha>` (kept 14 days). Nothing pushes the image or deploys it.

### Marketing site deploy

`.github/workflows/deploy-website.yml` builds and deploys `website/` to
Cloudflare Pages:

- automatically on a push to `main` that touches `website/**`, `.nvmrc` or the
  workflow itself;
- manually with `gh workflow run deploy-website.yml --ref main` (the workflow
  declares no `workflow_dispatch` inputs).

It needs the repository secrets `CLOUDFLARE_API_TOKEN` and
`CLOUDFLARE_ACCOUNT_ID` and the variable `PUBLIC_CF_ANALYTICS_TOKEN`. Local
equivalent of its checks, from `website/`:

```bash
npm ci --no-audit --no-fund && npm audit --audit-level=moderate && npm run check && npm run build
```

### Changelog

`CHANGELOG.md` collects user-visible changes under `## Unreleased`. No section
has ever been closed with a version or release date.

## Gates that exist today

| Gate | Command | What it proves |
|---|---|---|
| CI gate | `CI` workflow on the PR and on the push to `main` | Every lane selected by the changed paths passed. `main` has no branch protection, so the check is not required by GitHub. |
| Full local verification | `make verify` | Fresh PostgreSQL 18, generated-file drift, lint, dead code, `govulncheck`, frontend audit, unit, integration, HA, frontend build, bundle budgets, single-runtime E2E |
| Local qualification | `make qualify-local CONFIRM=reset` | Profiles `clean identity security tenant recovery`; evidence under `output/qualification/` |
| Load qualification | `make qualify-local PROFILE=load CONFIRM=reset` | About 73 minutes; needs a clean tree and `make frontend-install` |
| OCI qualification | `make qualify-oci-local CONFIRM=reset IMAGE=janusly:qualification` | Production-mode image: non-root user, labels, size budget, provenance, migrate, health, React shell, no-Anthropic fallback in Chromium |
| Supply-chain evidence | `make supply-chain IMAGE=janusly:qualification` | Provenance materials and a non-empty SBOM for that image |
| Website checks | `website-check.yml` (called from CI) | `npm audit`, site tests, Astro check, build |

`CONFIRM=reset` only removes the fixed Compose projects those scripts own. See
[development](development.md) for the lanes and
[local deployment](local-deployment.md) for the production checklist.

## First release, step by step

Each step names the decision it depends on. Stop at any step whose decision
has not been made.

1. **Agree the release with the owner.** Candidate commit on `main`, the
   version name (see *Versioning* below), and which surfaces ship. Nothing
   below starts without this.
2. **Release prep PR.** Rename `## Unreleased` in `CHANGELOG.md` to the agreed
   version heading with its date and open a new empty `## Unreleased` above
   it. Docs-only changes still run **CI gate**; merge only when it is green.
3. **Gates on the release commit.** In a clean worktree detached at the merge
   commit:

   ```bash
   make frontend-install
   make verify
   make qualify-local CONFIRM=reset
   make qualify-oci-local CONFIRM=reset IMAGE=janusly:qualification
   make supply-chain IMAGE=janusly:qualification
   ```

   Run `make qualify-local PROFILE=load CONFIRM=reset` too if the release
   claims capacity. Confirm that the CI run for the same commit is green.
   Its **Artifact** job runs only when that push changed product paths, so a
   docs-only prep merge has no CI artifact; the local gates are the evidence.
4. **Prerequisites.** The target environment, registry, browser build values
   and secrets in [Not set up yet](#not-set-up-yet) exist and are recorded.
   The environment contract is in [Railway deployment](railway.md) and
   [configuration](configuration.md).
5. **Build** the environment-specific image from the clean release commit
   with its browser values (see *Environment-specific image* below), then
   `docker run --rm <image> provenance` and record the image digest.
6. **Verify** that the image's commit and tree match the qualified commit,
   and that `artifacts/supply-chain/SHA256SUMS` checks out.
7. **STOP.** Show the owner the commit, version, changelog section, gate
   results and image digest. Publishing, tagging and deploying need the
   owner's explicit OK in that conversation.
8. **Publish.** Push the image, create the tag and the release notes, and
   deploy, using whatever the owner chose for each. No repository command
   does this today.
9. **Verify live.** On the public URL: `janusly migrate` as the pre-deploy
   step, `/healthz`, `/readyz`, `/health`, login, a controlled workflow, and
   the no-key fallback (the full list is
   [stop/go evidence](railway.md#stopgo-evidence-for-an-online-pilot)).
10. **Clean up.** Remove the release worktree and local images; keep
    `output/qualification/` and `artifacts/supply-chain/` evidence with the
    release record.

The marketing site needs no step above: merging a `website/` change to `main`
deploys it. Ship site copy that announces a release only after step 9.

## Not set up yet

Each item is an open decision for the owner. Until it is made, the matching
step above cannot run.

- **Versioning.** No scheme exists (SemVer, CalVer or commit-only), and no
  code reads a version. Decide the scheme, where it is recorded (tag only, or
  also an embedded field reported by `janusly provenance`), and the tag format.
- **Tags and GitHub Releases.** None exist. Decide whether a release is a
  signed or annotated tag, whether a GitHub Release carries notes and the
  supply-chain bundle, and who may create them.
- **Release workflow.** `.github/workflows/release.yml` builds and pushes
  multi-arch (`linux/amd64`, `linux/arm64`) OCI images with BuildKit provenance
  and SPDX SBOM attestations to `ghcr.io/johnny4young/janusly` on `v*.*.*` tag
  pushes or manual `workflow_dispatch`, and publishes a GitHub Release with
  `release-manifest.json` and `SHA256SUMS`. Local zero-toolchain evaluation uses
  `docker-compose.quickstart.yml`.
- **Signing and attestations.** BuildKit provenance and SPDX SBOM attestations
  are attached to pushed GHCR images; Cosign signing and key/keyless policy are
  still open decisions.
- **Environment-specific image.** The browser bundle embeds
  `VITE_SUPABASE_URL`, the Supabase publishable key and optional
  `VITE_DOCS_URL` at build time. `make build` and `make supply-chain` do not
  pass them, so their images carry empty values; only `docker-compose.yml`
  forwards them. Decide how the production image receives them and qualify
  that exact image.
- **Hosting.** No environment is deployed. [Railway](railway.md) is the only
  locally qualified shape and still needs the online pilot, PostgreSQL 18
  service, Supabase production project, secrets, spend limits and backups.
- **Backups and recovery objectives.** RPO, RTO, provider backups for
  PostgreSQL and Supabase, and credential-key escrow are undefined (see
  [local deployment](local-deployment.md#binary-snapshot-and-schema-compatibility)).
- **Upgrades of persisted data.** The schema is one fresh baseline with no
  upgrade path. Decide how a second release will treat a database created by
  the first before shipping it to real customers.
- **Required checks.** `main` is unprotected, so **CI gate** is advisory.
  Decide whether to require it before the first release.
- **Distribution terms.** `LICENSE` is AGPL-3.0-only, with a commercial
  license offered in `COMMERCIAL-LICENSE.md`. Decide what a customer receives
  (hosted service only, or an image) and which license applies to each.
