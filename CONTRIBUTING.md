# Contributing to WireShock

Thanks for helping! Bug reports, provider quirks, translations and code are all welcome.

## Ground rules

- Open an issue before large changes so we can agree on the approach.
- Keep pull requests focused. Every change should build and pass `cargo test --workspace`, plus `cargo clippy --workspace -- -D warnings` for Rust code.
- `crates/wireshock-mail` and `crates/wireshock-types` must keep compiling for `wasm32-unknown-unknown`, so avoid OS-specific APIs there:

  ```sh
  cargo check -p wireshock-mail --target wasm32-unknown-unknown
  ```
- The JSON contract lives in `crates/wireshock-types`. Prefer additive changes: the web app and the server ship together, but older cached clients may still be running.
- UI changes must work from 360 px wide, in light and dark mode, with the keyboard and with a screen reader. Touch targets must be at least 44 px.
- Never log or commit credentials, tokens or mail content. Test fixtures must use fictional people and companies.

## Protocol bugs

If a mail server misbehaves, a sanitized protocol transcript is the most useful thing you can send. Remove credentials and personal data first. We turn transcripts into regression tests in `crates/wireshock-mail/tests/`.

## License of contributions

WireShock is licensed under AGPL-3.0-only. By submitting a contribution, you agree that it is licensed under the same terms ("inbound = outbound"). Add a `Signed-off-by` line to your commits (`git commit -s`) to certify the [Developer Certificate of Origin](https://developercertificate.org/).

Mailbox features must ship with their MCP tools and permission behavior in the same change. See [AGENTS.md](AGENTS.md#ship-mailbox-features-through-mcp) for the release criteria.
