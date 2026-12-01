# AI assistant

Open **AI assistant** in the mailbox toolbar. The right panel starts closed. The panel connects external agents to WireShock and shows their pending mail requests.

## Connect a client

1. Sign in to WireShock and open **AI assistant**.
2. Choose Claude Code, Codex, Antigravity, Cursor, Grok Build, or Google ADK.
3. Select **Create access key** and copy the configuration into your client's private user configuration. For Google ADK, add the generated toolset to your agent's tools.
4. Start or reload your client and ask it to list your WireShock mail accounts.

Sign in to the agent through its own app. WireShock signs you into your mailbox and issues a separate, revocable key for each client. The client saves its configuration, so setup survives restarts. WireShock stores only a digest of the key. Copy the configuration before closing the panel and keep it out of shared repositories. Replace a key to generate a new one and invalidate its predecessor, or select **Revoke access** to disconnect it.

Hosted and self-hosted editions both expose the Model Context Protocol (MCP) at `/api/mcp`. Use HTTPS for non-local instances and ensure that the agent can reach the instance URL.

## Mail access and review

Agents can list connected mailbox addresses, search synced mail, read plain-text messages, create IMAP drafts, and archive messages. Draft creation and archiving take effect immediately.

Send, schedule, and delete tools create requests for approval. Open **Pending approvals** to see the recipient, subject, message, and any scheduled time, or the message affected by deletion. Approve the displayed action or dismiss it. Requests expire after 30 minutes. If a proposed send time has passed by the time you approve it, ask the agent to propose a new time. An agent key cannot approve requests or call WireShock's regular mailbox API.

## Draft a reply from a thread

1. Open a conversation and select **Draft with AI**.
2. Choose a provider preset or enter a custom public HTTPS base URL or full `/chat/completions` URL. Enter a model ID that supports Chat Completions and add the provider API key if required.
3. Save the provider and select **Generate reply**. WireShock shares recent plain-text thread context with that endpoint and opens the result in its reply composer for editing.

Presets include OpenRouter, OpenCode Zen, OpenAI, Groq, Mistral, DeepSeek, and xAI. Provider settings follow your WireShock account. The saved API key is encrypted and can be replaced or removed in **Reply provider settings**. OpenCode Zen routes different models to different APIs, so select a Chat Completions model such as `deepseek-v4-flash`. [OpenCode Zen model and endpoint reference](https://opencode.ai/docs/zen)
