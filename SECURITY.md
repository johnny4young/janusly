# Security policy

## Reporting a vulnerability

If you discover a security issue in Janusly, please email
**security@janusly.com** with a description, a minimal reproducer, and your
assessment of impact and severity. We aim to acknowledge reports within two
business days and to have a fix or mitigation in place for `high` and
`critical` issues within thirty days.

Please do not open a public GitHub issue for security-sensitive reports. Use
the email address above so we can coordinate disclosure responsibly.

## Supported branches

Security fixes ship on the default branch (`main`). Older branches are not
maintained.

## Dependency scanning

On pull requests and pushes to `main`, CI scans each area the change touches:
`pnpm audit --audit-level=moderate` for `/web`, `npm audit --audit-level=moderate`
for `/website`, and `cargo deny check` (advisories, bans, licenses, sources) for
the Rust workspace.

`rust/deny.toml` ignores two informational "unmaintained" notices, neither of
which reports a vulnerability: RUSTSEC-2026-0543 (`chrono`, used directly and
through `sqlx`) and RUSTSEC-2026-0555 (`chrono-tz`, used directly). Any other
temporary exception must be documented here with the dependency chain,
applicability analysis, removal condition, and review date.
