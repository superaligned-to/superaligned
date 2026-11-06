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

## Secret handling

memory's rule is that credential material is never logged, audited, echoed in
an error body, or carried by a backup archive. The material sign-in added comes
in four kinds, and each has one home (provider API keys keep the existing
rules: environment or the 0600 settings store, never read back):

- **The signing key** (`<dataDir>-auth/signing-key.json`): a P-256 private JWK
  at 0600, kept outside the data directory by construction. The server refuses
  a key file inside the archived tree, or one with any group or world
  permission bit, rather than warning and using it. The key is generated on
  first need and reused; instances that do not share it cannot verify each
  other's tokens, so sharing sessions across replicas means sharing the key.
- **The Google client secret**: `MEMORY_GOOGLE_CLIENT_SECRET` in the service
  environment, or the settings store. It is reported as set or unset and can
  never be read back, and it is the one secret stored in cleartext at rest,
  the store rides the data-directory archive.
- **Harness credentials** (`harness-credential.json`, 0600, beside
  `harness.json`): the rotating refresh and access tokens a machine holds. A
  file readable beyond its owner is refused on read, not warned about, and the
  hook writes it atomically under a cross-process lock. The server stores only
  digests of the matching refresh tokens, session ids, authorization codes and
  client secrets, so a copied credential store yields no usable refresh token
  or session id. The signing key beside them is the exception, and even it
  alone buys no request: every access token is checked against a live grant
  record on the way in, so a forged token still fails.
- **Machine client secrets**: shown once when provisioned and stored as a
  salted digest. With `--credential-file` the secret is written 0600 for an
  unattended caller and never printed; the machine exchanges it for a
  short-lived access token.

Nothing in this list appears in a log line, an audit record, an error body,
redacted settings metadata or a `GET` response. Automated redaction covers the credential
shapes (`mn_`/`nr_` tokens, JWTs, base64url codes) and auth-shaped field names,
and a source guard asserts no auth module can put a presented credential into
a log, an error body or an audit record. OAuth error responses interpolate
fixed prose and provider error codes only, never codes, secrets or tokens.

If a credential leaks, revoke it with `POST /v1/credentials/revoke` for a single
credential, `memory auth machine revoke <client-id>` for a machine, or
`memory auth admin remove <email>` for a person. Revocation takes effect on
the next request. Rotate the Google client secret in the console, and re-run `memory install <harness>` (or
`memory auth login`) on the affected machines. If the signing key is
compromised, remove `<dataDir>-auth/signing-key.json` and restart: a new key is
generated and every outstanding access token stops verifying, at the cost of a
fresh sign-in.
