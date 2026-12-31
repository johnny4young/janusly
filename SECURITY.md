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

On pull requests and pushes to `main`, CI scans each area the change touches:
`pnpm audit --audit-level=moderate` for `/web`, `npm audit --audit-level=moderate`
for `/website`, and `cargo deny check` (advisories, bans, licenses, sources) for
the Rust workspace.

`rust/deny.toml` ignores two informational "unmaintained" notices:

- **Advisories:** RUSTSEC-2026-0543 (`chrono`) and RUSTSEC-2026-0555 (`chrono-tz`).
- **Dependency chain:** the Rust crates use both directly; `sqlx` and `chrono-tz`
  also bring in `chrono`.
- **Applicability:** neither notice reports a vulnerability. Vulnerabilities and
  yanked crates still fail the check.
- **Removal condition:** both crates are replaced by `jiff`, including the `sqlx`
  `chrono` feature.
- **Review date:** 2027-03-31.

Any temporary exception must be documented here with the dependency chain,
applicability analysis, removal condition, and review date.
