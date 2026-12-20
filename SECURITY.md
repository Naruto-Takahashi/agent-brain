# Security Policy

## Scope

`agent-brain` handles local knowledge bases, secret scanning, and multi-agent boundaries. We take security issues seriously, including:
- Secret scanner or `pre-commit` guard bypasses
- Unauthorized writes to protected zones (`sources/`, human journals) or path traversal
- Prompt injection framing escapes

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities.
Instead, use **GitHub Security Advisories** ("Report a vulnerability" in the repository's Security tab) so we can investigate and coordinate a fix before public disclosure.
