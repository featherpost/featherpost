# Security policy

## Reporting a vulnerability

Please **do not open a public issue** for security problems.

Report vulnerabilities privately through GitHub: **Security → Report a vulnerability** on this repository (GitHub Private Vulnerability Reporting). Include steps to reproduce, the affected version, and the impact you expect.

We aim to acknowledge reports within 7 days and to publish a fix and advisory as soon as one is available. We are happy to credit reporters in the advisory.

## Supported versions

Featherpost is pre-1.0. Only the latest release series receives security fixes.

| Version | Supported |
|---------|-----------|
| 0.4.x (release candidates included) | Yes (security fixes) |
| < 0.4   | No |

## Scope notes

Featherpost is designed so that untrusted content (static HTML posts, uploaded themes) cannot reach admin sessions. In `split` mode these run on separate origins; in `single` mode HTML posts are sandboxed with CSP. Reports that break these boundaries are especially welcome.
