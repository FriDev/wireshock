# WireShock agent instructions

## Ship mailbox features through MCP

WireShock ships the same mailbox capabilities in the hosted and self-hosted editions. A feature that reads or changes mailbox data, user mail preferences, or the user's mail workflows must ship with its MCP equivalent in the same change. Reuse the shared backend implementation in `crates/wireshock-backend` so the app and MCP enforce the same validation, tenant boundaries, plan limits, and delivery behavior.

- Add or update a tool in `crates/wireshock-backend/src/tenant/mcp.rs` with a stable name, a user-facing label, a precise input schema, and appropriate read/destructive annotations. Register it in the per-client permission catalog and verify its behavior with **Don’t allow**, **Ask for permission**, and **Allow all**.
- Keep existing keys and policies backward compatible. Newly added tools default to **Don’t allow** for previously saved policies. Update applicable presets and explain permission and approval behavior in `docs/AI.md`.
- Require WireShock approval for the exact arguments in **Ask for permission** mode, including read operations. Return a review ID while pending and expose the outcome only to the requesting connection. Approval must be one-time and use the signed-in UI. Never add a route allowing agent keys to change their own policy or approve their own requests.
- Keep credential entry and export, sign-in, account recovery, billing, administration, installation, and device-local UI controls in their first-party flows. Call out any such exception in the feature's release notes or PR description.
- Verify tool discovery, direct invocation, and approval behavior before marking the feature ready. A UI-only implementation of a mailbox feature is incomplete.
