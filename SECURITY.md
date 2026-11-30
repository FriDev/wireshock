# Security policy

WireShock handles email and account credentials, so we take security reports seriously.

## Reporting a vulnerability

Please **do not open a public issue**. Report it privately instead, either way:

- GitHub: **Security → Report a vulnerability** on this repository (private advisory), or
- Email **security@wireshock.com**

Include the affected version or commit, the edition (hosted or self-hosted), reproduction steps and the impact. We aim to acknowledge reports within 3 business days and to publish a fix and an advisory once it's resolved. Reporters are credited unless they ask not to be.

## Scope

- The hosted service at app.wireshock.com, and the code in this repository: the web app, the backend core and its adapters, and the mail engine.
- Out of scope: self-hosted instances run by third parties (contact their operator), social engineering, and denial of service from volumetric traffic.

## Security model, briefly

- **Both editions run the same backend code.** Mail credentials and OAuth refresh tokens are encrypted at rest with AES-256-GCM, using per-user keys derived from the instance master key. Each user's mail cache lives in its own isolated database. Sessions use HttpOnly cookies with CSRF protection, and passkeys are verified server-side. Email HTML is rendered in a sandboxed frame under a strict CSP.
- **Hosted edition:** operated by WireShock on Cloudflare. Each user's data lives in its own Durable Object (SQLite).
- **Self-hosted edition:** operated by you. Protect the data directory and back up the master key: losing it makes every connected account unreadable.
