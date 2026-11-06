# Security policy

## Reporting a vulnerability

Please do not open a public issue for a suspected vulnerability.

Use GitHub's private vulnerability reporting form:

<https://github.com/superaligned-to/memory/security/advisories/new>

Include the affected version or commit, reproduction steps, impact, and any
suggested mitigation. Please allow time for investigation before publishing
details.

## Supported versions

memory by superaligned is pre-1.0. Security fixes are applied to the latest code on `main`.

## Local access

The OSS service has no authentication. Every request to it is a local
administrator, so it binds to loopback by default and refuses a non-loopback
`listenAddress` unless `MEMORY_AUTH_EXPOSURE_ACKNOWLEDGED=1` acknowledges that
every reachable client gets full access.

## Secret handling

Provider API keys live in the environment or the 0600 settings store. They are
reported as set or unset, never read back, and never logged, audited or echoed
in an error body. Log scrubbing redacts credential-shaped values before a line
is written.
