# Security Policy

Superaligned is built by Superaligned Srl as a local-first memory engine and hosted Personal Cloud service. Protecting private user graphs, authentication credentials, and local agent environments is a primary engineering requirement.

## Supported Versions

Security updates are published for the latest minor release line:

| Version | Supported |
| ------- | --------- |
| `0.5.x` | Yes       |
| `< 0.5` | No        |

## Reporting a Vulnerability

Please report suspected security vulnerabilities privately by emailing **<security@superaligned.to>**.

**Do not open public GitHub issues or pull requests for suspected security vulnerabilities.**

To help us investigate quickly, include:

- Affected component (`superaligned-server`, `superaligned` CLI, `superaligned-worker`, SDK, or `platform.superaligned.to` Personal Cloud) and version or commit SHA
- Clear reproduction steps or a minimal proof of concept
- Potential impact and any suggested remediation

## Response Timeline

- **Acknowledgement:** Within 48 hours of receipt
- **Initial triage and severity assessment:** Within 5 business days
- **Remediation and coordinated disclosure:** We coordinate fix releases and public disclosure timelines directly with the reporter once a patch is verified.

## Scope and Architecture Guarantees

- **Local OSS:** Loopback-bound by default (`127.0.0.1`), zero mandatory cloud telemetry, and BYOK inference credentials stored locally on your machine.
- **Bearer Tokens:** Authenticated servers (`auth_mode = "tokens"`) hash tokens with SHA-256 at rest and enforce catalog roles and per-graph grants.
- **Personal Cloud (`platform.superaligned.to`):** The Superaligned graph engine runs strictly on private internal networking with no public IPs; every graph is isolated per user account behind verified OAuth/magic-link sessions or scoped credentials.

## Other Contacts

- Product support: <support@superaligned.to>
- Billing and subscriptions: <billing@superaligned.to>
- General and Enterprise inquiries: <info@superaligned.to>
