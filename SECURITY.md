# Security policy

## Reporting a vulnerability

Please do not open a public issue for a suspected vulnerability.

Use GitHub's private vulnerability reporting form:

<https://github.com/superaligned-to/bfm/security/advisories/new>

Include the affected version or commit, reproduction steps, impact, and any
suggested mitigation. Please allow time for investigation before publishing
details.

## Supported versions

BFM by superaligned is pre-1.0. Security fixes are applied to the latest code on `main`.

## Local access

With `auth_mode = "none"`, the default, the service has no authentication:
every request to it is an administrator, so it listens on loopback only and
refuses to start on another address. A non-loopback `listen_address` and the
self-host image need `auth_mode = "tokens"`, where every request carries the
bearer token of a declared account and the server stores only the token's
SHA-256.

## Secret handling

Provider API keys live in the config file or the environment. They are
reported as set or unset, never read back, and never logged, audited or echoed
in an error body. Log scrubbing redacts credential-shaped values before a line
is written.
