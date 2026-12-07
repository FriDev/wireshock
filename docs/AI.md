# AI assistant

Open **AI assistant** in the mailbox toolbar. The right panel starts closed. The panel shows pending mail requests. Set up external agents in **Settings → AI**.

## Connect a client

1. Sign in to WireShock and open **Settings → AI → Agent connections (MCP)**.
2. Choose Claude Code, Codex, Antigravity, Cursor, Grok Build, or Google ADK.
3. Choose a permission preset or customize individual tools, then select **Save permissions**.
4. Select **Create access key** and copy the configuration into your client's private user configuration. For Google ADK, add the generated toolset to your agent's tools.
5. Start or reload your client and ask it to list your WireShock mail accounts.

Sign in to the agent through its own app. WireShock signs you into your mailbox and issues a separate, revocable key for each client. The client saves its configuration, so setup survives restarts. WireShock stores only a digest of the key. Copy the configuration before closing the panel and keep it out of shared repositories. Replace a key to generate a new one and invalidate its predecessor, or select **Revoke access** to disconnect it.

Hosted and self-hosted editions both expose the Model Context Protocol (MCP) at `/api/mcp`. Use HTTPS for non-local instances and ensure that the agent can reach the instance URL.

## Mail access and review

Permissions apply to the selected client. Each tool can be set to **Don’t allow**, **Ask for permission**, or **Allow all**. Disabled tools are hidden and blocked even if the agent still has a cached tool list. **Allow all** lets that client invoke the specific tool without a WireShock approval.

| Preset | What the agent can do |
| --- | --- |
| Block all | No mailbox tools. |
| Read only | Browse, search, and read mailbox data, including attachments, with changes blocked. |
| Review changes | Read mailbox data directly and request approval for changes. This is the default for new connections. |
| Ask every time | Request approval for every mailbox tool, including reads. |

Existing connected keys keep their original eight tool permissions until you change their policy. A preset is a snapshot. Tools added later start disabled until you enable them or reapply a preset. After saving, refresh your client's tool list or reconnect if the client caches it.

Available workflows include advanced search, folders, threads, attachment download, compose and draft updates, replies and forwards, sending and scheduling, read state, pins, archive, Trash, delete, spam, moves, snooze, categories, tags, unsubscribe, invitations and RSVPs, syncing, mailbox profiles and signatures, mail preferences, and AI drafting with a configured provider. The server lists each tool and its input schema via `tools/list`. Files can be downloaded in 512 KiB chunks. Tool calls accept up to 1 MiB of request data, and requests that need approval accept up to 512 KiB of arguments.

Open tracking is off by default. Use `read_mail_settings` and `update_mail_preferences` for the `track_sent_opens` default, or pass `track_open` to `send_email` or `schedule_email` to override it for one message. `read_open_tracking` returns message-level image fetch activity for a tracked message in Sent. Existing permissions leave this new tool disabled until enabled. The read-only and review-changes presets allow it directly, while Ask every time requires an approval for the exact message ID. Image fetches are approximate and activity expires 30 days after SMTP acceptance.

For tools set to **Ask for permission**, open **AI assistant → Pending approvals**. Review the details and approve or dismiss the request. Approvals execute once and expire after 30 minutes. The agent can check its own requests using `get_request_status`. Replacing or revoking a key, or changing its permissions, clears that client's approval history and pending requests. If a scheduled send time passes before approval, ask the agent to propose a new time.

## Draft a reply from a thread

1. In **Settings → AI**, add one or more reply providers. Choose a preset or enter a public HTTPS base URL or full `/chat/completions` URL. Add an API key if required. WireShock loads each saved provider’s model catalog and can remember its default model.
2. Open a conversation and select **Reply** or **Reply all**. In the composer, select **Draft with AI**.
3. Choose a provider and model, then select **Generate reply**. If the provider does not list models, enter a model ID manually.
4. Review the preview and select **Insert draft** to add it to your reply. You can edit the reply before sending.

WireShock shares recent plain-text thread context with the selected provider only when you generate. Provider settings follow your WireShock account and API keys are encrypted. OpenCode requests include a session ID that stays stable for each conversation. [OpenCode Go session guidance](https://opencode.ai/docs/console/go/#where-can-i-use-it)
