# Security policy

## Reporting a vulnerability

Report it privately through GitHub:
[Report a vulnerability](https://github.com/ozdotcomputer/desktop/security/advisories/new).
Do not open a public issue.

Include what you found, how to reproduce it, and the version you tested. We
reply within five business days.

## Supported versions

Only the latest release gets fixes. There are no backport branches.

When a release has a known security problem we publish a GitHub Security
Advisory naming the affected range. Clients in that range get an announced
cutoff date, after which runtimes reject them with `426 Upgrade Required`.
