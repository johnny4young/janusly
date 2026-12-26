# Security policy

## Reporting a vulnerability

If you discover a security issue in Janusly, please report it privately via
[GitHub Private Vulnerability Reporting](https://github.com/johnny4young/janusly/security/advisories/new)
or email **security@janusly.com** with a description, a minimal reproducer, and
your assessment of impact and severity. We aim to acknowledge reports within two
business days and to have a fix or mitigation in place for `high` and
`critical` issues within thirty days.

Please do not open a public GitHub issue for security-sensitive reports. Use
private disclosure so we can coordinate remediation responsibly.

## Supported branches

Security fixes ship on the default branch (`main`). Older branches are not
maintained.

## Dependency scanning

CI runs `pnpm audit:ci` (`pnpm audit --audit-level=moderate`) for `/web`,
`npm audit --audit-level=moderate` for `/website`, and
`cargo deny check` (advisories, bans, licenses, sources) for the Rust workspace
on every push and pull request.
Any temporary exception in `rust/deny.toml` must be documented with its
dependency chain, applicability analysis, removal condition, and review date.
