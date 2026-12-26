## Summary

<!-- Explain the problem and solution concisely. Reference linked issues with `Fixes #123` or `Refs #123`. -->

## Verification

- [ ] `make verify-fast` (or relevant Go/web/website checks listed below)
- [ ] `make generate` leaves no drift (if SQLC, OpenAPI, pricing, or API types/guards changed)
- [ ] `scripts/verify-isolated.sh schema` updated `schema.sql` (if `00001_baseline.sql` changed)
- [ ] Before/After screenshots attached (if UI, layout, theme, or visible copy changed)

## Contribution License

By submitting this pull request, I confirm that my contribution is provided under the terms described in [CONTRIBUTING.md](CONTRIBUTING.md) and [COMMERCIAL-LICENSE.md](COMMERCIAL-LICENSE.md).
