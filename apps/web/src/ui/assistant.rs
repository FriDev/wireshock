use std::{collections::BTreeMap, time::Duration};

use leptos::html;
use leptos::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};
use wasm_bindgen_futures::spawn_local;
use wireshock_types::{AssistantAction, AssistantMail, AssistantReview, McpPermission};

use super::icon;
use crate::{api, js, state::app};

const CLIENTS: &[(&str, &str)] = &[
    ("claude-code", "Claude Code"),
    ("codex", "Codex"),
    ("antigravity", "Antigravity"),
    ("cursor", "Cursor"),
    ("grok-build", "Grok Build"),
    ("google-adk", "Google ADK"),
];

#[derive(Clone, Copy)]
pub struct AssistantOpen(pub RwSignal<bool>);

#[derive(Clone, Deserialize)]
struct Credential {
    endpoint: String,
    token: String,
}

#[component]
pub fn AssistantToggle() -> impl IntoView {
    let open = expect_context::<AssistantOpen>().0;
    let app = app();
    view! {
        <Show when=move || !app.demo.get()>
            <button type="button" class="icon-btn assistant-toggle" class:on=move || open.get()
                aria-label="AI assistant" title="AI assistant" aria-expanded=move || open.get().to_string()
                aria-controls=move || open.get().then_some("assistant-panel")
                on:click=move |_| open.update(|value| *value = !*value)>
                {icon("sparkles")}
            </button>
        </Show>
    }
}

#[component]
pub fn AssistantPanel() -> impl IntoView {
    let open = expect_context::<AssistantOpen>().0;
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let refresh = RwSignal::new(0);
    let close_button = NodeRef::<html::Button>::new();
    let panel = NodeRef::<html::Aside>::new();
    let is_fullscreen = || {
        web_sys::window()
            .and_then(|window| window.match_media("(max-width: 600px)").ok().flatten())
            .is_some_and(|media| media.matches())
    };
    let fullscreen = RwSignal::new(is_fullscreen());
    let resize =
        window_event_listener(leptos::ev::resize, move |_| fullscreen.set(is_fullscreen()));
    on_cleanup(move || resize.remove());
    super::overlays::restore_focus_on_cleanup();

    let review_poll = RwSignal::new(0);
    if let Ok(timer) = leptos::leptos_dom::helpers::set_interval_with_handle(
        move || {
            if !busy.get_untracked()
                && web_sys::window()
                    .and_then(|w| w.document())
                    .is_some_and(|d| d.visibility_state() == web_sys::VisibilityState::Visible)
            {
                review_poll.update(|value| *value += 1);
            }
        },
        Duration::from_secs(15),
    ) {
        on_cleanup(move || timer.clear());
    }
    let reviews = LocalResource::new(move || {
        refresh.track();
        review_poll.track();
        api::get::<Vec<AssistantReview>>("/api/assistant/reviews")
    });
    Effect::new(move |_| {
        if let Some(button) = close_button.get() {
            let _ = button.focus();
        }
    });
    view! {
        <aside class="assistant-panel" id="assistant-panel" node_ref=panel aria-labelledby="assistant-title"
            role=move || if fullscreen.get() { "dialog" } else { "complementary" }
            aria-modal=move || fullscreen.get().then_some("true")
            on:keydown=move |ev| {
                ev.stop_propagation();
                if ev.key() == "Escape" {
                    ev.prevent_default();
                    open.set(false);
                } else if fullscreen.get_untracked() {
                    if let Some(panel) = panel.get_untracked() {
                        super::overlays::trap_tab(&ev, &panel);
                    }
                }
            }>
            <header class="assistant-head">
                {icon("sparkles")}
                <h2 id="assistant-title">"AI assistant"</h2>
                <button node_ref=close_button type="button" class="icon-btn" aria-label="Close AI assistant"
                    on:click=move |_| open.set(false)>{icon("x")}</button>
            </header>
            <div class="assistant-body">
                <section class="assistant-section" aria-labelledby="assistant-review-title">
                    <div class="assistant-row">
                        <h3 id="assistant-review-title">"Pending approvals"</h3>
                        <button type="button" class="icon-btn" title="Refresh approvals" aria-label="Refresh approvals"
                            disabled=move || busy.get() on:click=move |_| refresh.update(|value| *value += 1)>
                            {icon("refresh")}
                        </button>
                    </div>
                    {move || match reviews.get() {
                        None => view! { <p role="status"><super::ai_reply::FlowLoading label="Loading approvals…" /></p> }.into_any(),
                        Some(Err(err)) => view! { <p role="alert">{err.message()}</p> }.into_any(),
                        Some(Ok(items)) if items.is_empty() => view! {
                            <p>"Requests from connected agents will appear here for review."</p>
                        }.into_any(),
                        Some(Ok(items)) => view! {
                            <For each=move || items.clone() key=|review| review.id.clone()
                                children=move |review| view! { <ReviewCard review busy error refresh /> } />
                        }.into_any(),
                    }}
                </section>
                <a class="btn ghost" href="#/settings/ai">"AI settings"</a>
                {move || error.get().map(|msg| view! { <p role="alert" class="assistant-error">{msg}</p> })}
            </div>
        </aside>
    }
}

#[component]
pub(super) fn AgentConnections() -> impl IntoView {
    let app = app();
    let provider = RwSignal::new(CLIENTS[0].0.to_string());
    let credential = RwSignal::new(None::<Credential>);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let refresh = RwSignal::new(0);
    let connections = LocalResource::new(move || {
        refresh.track();
        api::get::<Vec<String>>("/api/assistant/connections")
    });
    let active = move || {
        connections
            .get()
            .and_then(Result::ok)
            .is_some_and(|connections| connections.contains(&provider.get()))
    };

    let create_key = move |_| {
        let path = format!("/api/assistant/connections/{}", provider.get_untracked());
        error.set(None);
        busy.set(true);
        spawn_local(async move {
            let result = api::post::<_, Credential>(&path, &json!({})).await;
            if busy.try_set(false).is_some() {
                return;
            }
            match result {
                Ok(key) => {
                    credential.set(Some(key));
                    refresh.update(|value| *value += 1);
                }
                Err(err) => error.set(Some(err.message())),
            }
        });
    };

    let disconnect = move |_| {
        let path = format!("/api/assistant/connections/{}", provider.get_untracked());
        error.set(None);
        busy.set(true);
        spawn_local(async move {
            let result = api::delete::<Value>(&path).await;
            if busy.try_set(false).is_some() {
                return;
            }
            match result {
                Ok(_) => {
                    credential.set(None);
                    refresh.update(|value| *value += 1);
                }
                Err(err) => error.set(Some(err.message())),
            }
        });
    };

    view! {
        <section class="set-card ai-settings-card ai-agent-settings" aria-labelledby="assistant-connect-title">
            <h3 id="assistant-connect-title">"Agent connections (MCP)"</h3>
            <p>"Choose what each agent can do with your mailbox."</p>
            <label for="assistant-client">"Agent client"</label>
            <select id="assistant-client" prop:value=move || provider.get() disabled=move || busy.get()
                on:change=move |ev| {
                    provider.set(event_target_value(&ev));
                    credential.set(None);
                }>
                {CLIENTS.iter().map(|(id, label)| view! {
                    <option value=*id>{*label}</option>
                }).collect_view()}
            </select>
            <For each=move || [provider.get()] key=|provider| provider.clone()
                children=move |provider| view! { <AgentPermissions provider /> } />
            {move || match connections.get() {
                None => view! { <p role="status"><super::ai_reply::FlowLoading label="Loading connections…" /></p> }.into_any(),
                Some(Err(err)) => view! { <p role="alert">{err.message()}</p> }.into_any(),
                Some(Ok(_)) => view! {
                    <div class="assistant-row">
                        <button type="button" class="btn primary sm" disabled=move || busy.get()
                            on:click=create_key>{move || if active() { "Replace access key" } else { "Create access key" }}</button>
                        <Show when=active>
                            <button type="button" class="btn ghost sm" disabled=move || busy.get()
                                on:click=disconnect>"Revoke access"</button>
                        </Show>
                    </div>
                    <Show when=active>
                        <p>"Replacing or revoking the key ends access for the previous setup."</p>
                    </Show>
                }.into_any(),
            }}
            {move || credential.get().map(|key| {
                let setup = client_config(&provider.get(), &key);
                view! {
                    <p>"Use this configuration in your agent. The key is shown here once. Keep it private."</p>
                    <p><strong>{setup.0}</strong></p>
                    <pre class="assistant-config">{setup.1.clone()}</pre>
                    <button type="button" class="btn sm" on:click=move |_| {
                        let value = setup.1.clone();
                        spawn_local(async move {
                            match js::copy_text(&value).await {
                                Ok(_) => app.toast_ok("Configuration copied"),
                                Err(_) => app.toast_err("Could not copy configuration"),
                            }
                        });
                    }>"Copy configuration"</button>
                }
            })}
            {move || error.get().map(|msg| view! { <p role="alert" class="assistant-error">{msg}</p> })}
        </section>
    }
}

type PermissionMap = BTreeMap<String, McpPermission>;

#[derive(Clone, Deserialize)]
struct PermissionCatalog {
    permissions: PermissionMap,
    tools: Vec<PermissionTool>,
    presets: Vec<PermissionPreset>,
}

#[derive(Clone, Deserialize)]
struct PermissionTool {
    name: String,
    label: String,
    description: String,
    read_only: bool,
}

#[derive(Clone, Deserialize)]
struct PermissionPreset {
    label: String,
    description: String,
    permissions: PermissionMap,
}

#[component]
fn AgentPermissions(provider: String) -> impl IntoView {
    let path = StoredValue::new(format!("/api/assistant/permissions/{provider}"));
    let resource = LocalResource::new(move || async move {
        api::get::<PermissionCatalog>(&path.get_value()).await
    });
    view! {
        {move || match resource.get() {
            None => view! { <p role="status">"Loading tool permissions…"</p> }.into_any(),
            Some(Err(err)) => view! { <p role="alert">{err.message()}</p> }.into_any(),
            Some(Ok(catalog)) => view! { <PermissionEditor catalog path=path.get_value() /> }.into_any(),
        }}
    }
}

#[component]
fn PermissionEditor(catalog: PermissionCatalog, path: String) -> impl IntoView {
    let saved = RwSignal::new(catalog.permissions.clone());
    let draft = RwSignal::new(catalog.permissions);
    let busy = RwSignal::new(false);
    let message = RwSignal::new(None::<(bool, String)>);
    let path = StoredValue::new(path);
    let presets = StoredValue::new(catalog.presets);
    let changes = move || draft.with(|draft| saved.with(|saved| draft != saved));
    let selected_preset = move || {
        draft.with(|draft| {
            presets.with_value(|presets| {
                presets.iter().position(|preset| {
                    preset
                        .permissions
                        .iter()
                        .all(|(name, value)| *value == draft.get(name).copied().unwrap_or_default())
                })
            })
        })
    };
    let select_preset = move |event| {
        if let Ok(index) = event_target_value(&event).parse::<usize>() {
            if let Some(preset) = presets.with_value(|items| items.get(index).cloned()) {
                draft.set(preset.permissions);
                message.set(None);
            }
        }
    };
    let save = move |_| {
        let data = draft.get_untracked();
        let path = path.get_value();
        busy.set(true);
        message.set(None);
        spawn_local(async move {
            let result = api::post::<_, Value>(&path, &data).await;
            if busy.try_set(false).is_some() {
                return;
            }
            match result {
                Ok(_) => {
                    saved.set(data);
                    message.set(Some((true, "Permissions saved".into())));
                }
                Err(err) => message.set(Some((false, err.message()))),
            }
        });
    };

    view! {
        <div class="agent-permissions">
            <label for="agent-permission-preset">"Permission preset"</label>
            <select id="agent-permission-preset" disabled=move || busy.get()
                prop:value=move || selected_preset().map(|index| index.to_string()).unwrap_or_default()
                on:change=select_preset>
                <option value="" disabled>"Custom"</option>
                {presets.with_value(|presets| presets.iter().enumerate().map(|(index, preset)| view! {
                    <option value=index.to_string()>{preset.label.clone()}</option>
                }).collect_view())}
            </select>
            <p>{move || selected_preset().and_then(|index| presets.with_value(|items|
                items.get(index).map(|preset| preset.description.clone())))
                .unwrap_or_else(|| "Custom permissions for this agent.".into())}</p>
            <p>"Ask for permission sends each request to Pending approvals in the AI assistant panel."</p>
            <details>
                <summary>"Customize individual tools"</summary>
                <div class="agent-tool-list">
                    {[("Read and browse", true), ("Make changes", false)].into_iter().map(|(label, read_only)| {
                        let tools = catalog.tools.iter().filter(|tool| tool.read_only == read_only).cloned().collect::<Vec<_>>();
                        view! {
                            <h4>{label}</h4>
                            {tools.into_iter().map(|tool| view! { <ToolPermission tool draft busy message /> }).collect_view()}
                        }
                    }).collect_view()}
                </div>
            </details>
            <div class="assistant-row agent-permission-actions">
                <button type="button" class="btn primary sm" disabled=move || busy.get() || !changes()
                    on:click=save>{move || if busy.get() { "Saving…" } else { "Save permissions" }}</button>
                {move || message.get().map(|(ok, text)| view! {
                    <p role=if ok { "status" } else { "alert" } class:assistant-error=!ok>{text}</p>
                })}
            </div>
        </div>
    }
}

#[component]
fn ToolPermission(
    tool: PermissionTool,
    draft: RwSignal<PermissionMap>,
    busy: RwSignal<bool>,
    message: RwSignal<Option<(bool, String)>>,
) -> impl IntoView {
    let id = format!("permission-{}", tool.name);
    let hint = format!("{id}-description");
    let name = StoredValue::new(tool.name);
    let has_description = tool.label != tool.description;
    view! {
        <div class="agent-tool">
            <div>
                <label for=id.clone()>{tool.label}</label>
                {has_description.then(|| view! { <p id=hint.clone()>{tool.description}</p> })}
            </div>
            <select id=id aria-describedby=has_description.then_some(hint) disabled=move || busy.get()
                prop:value=move || match draft.with(|draft| name.with_value(|name| draft.get(name).copied())).unwrap_or_default() {
                    McpPermission::Deny => "deny",
                    McpPermission::Ask => "ask",
                    McpPermission::Allow => "allow",
                }
                on:change=move |event| {
                    let permission = match event_target_value(&event).as_str() {
                        "ask" => McpPermission::Ask,
                        "allow" => McpPermission::Allow,
                        _ => McpPermission::Deny,
                    };
                    draft.update(|draft| { draft.insert(name.get_value(), permission); });
                    message.set(None);
                }>
                <option value="deny">"Don’t allow"</option>
                <option value="ask">"Ask for permission"</option>
                <option value="allow">"Allow all"</option>
            </select>
        </div>
    }
}

#[component]
fn ReviewCard(
    review: AssistantReview,
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    refresh: RwSignal<i32>,
) -> impl IntoView {
    let app = app();
    let client = CLIENTS
        .iter()
        .find(|(id, _)| *id == review.provider)
        .map_or("Agent", |(_, name)| *name);
    let expires = js::fmt_time(review.expires_at as f64);
    let (label, summary) = match review.action {
        AssistantAction::Tool {
            name,
            arguments,
            preview,
        } => {
            let title = if preview.title.is_empty() {
                name.replace('_', " ")
            } else {
                preview.title
            };
            let mut arguments = arguments;
            if let Some(attachments) = arguments
                .get_mut("attachments")
                .and_then(Value::as_array_mut)
            {
                for attachment in attachments {
                    if let Some(fields) = attachment.as_object_mut() {
                        fields.remove("data");
                    }
                }
            }
            let timed_action = arguments["send_at"]
                .as_i64()
                .or_else(|| arguments["until"].as_i64())
                .map(|time| {
                    format!(
                        "{} at {} (local time)",
                        js::fmt_date(time as f64, true),
                        js::fmt_time(time as f64)
                    )
                });
            let details = if arguments
                .as_object()
                .is_some_and(|fields| fields.is_empty())
            {
                None
            } else {
                Some(serde_json::to_string_pretty(&arguments).unwrap_or_default())
            };
            ("Approve request", view! {
                <p><strong>{title}</strong></p>
                {preview.messages.into_iter().map(|message| view! {
                    <p><strong>{if message.subject.is_empty() { "No subject".into() } else { message.subject }}</strong>
                        " · "{message.sender}</p>
                }).collect_view()}
                {preview.destination.map(|folder| view! { <p>{format!("Destination folder {folder}")}</p> })}
                {timed_action.map(|time| view! { <p>{time}</p> })}
                {details.map(|data| view! { <pre class="assistant-config">{data}</pre> })}
            }.into_any())
        }

        AssistantAction::Send { mail } => ("Send email", mail_preview(mail, None).into_any()),
        AssistantAction::Schedule { mail, send_at } => (
            "Schedule email",
            mail_preview(mail, Some(send_at)).into_any(),
        ),
        AssistantAction::Delete { message, permanent } => (
            if permanent {
                "Delete permanently"
            } else {
                "Move to Trash"
            },
            view! {
                <p><strong>{message.subject}</strong></p>
                <p>{message.from.email}" · "{js::fmt_date(message.date as f64, true)}</p>
            }
            .into_any(),
        ),
    };
    let action = StoredValue::new(format!("/api/assistant/reviews/{}", review.id));
    let submit = move |approve| {
        let path = action.get_value();
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result = if approve {
                api::post::<_, Value>(&format!("{path}/approve"), &json!({})).await
            } else {
                api::delete::<Value>(&path).await
            };
            if busy.try_set(false).is_some() {
                return;
            }
            refresh.update(|value| *value += 1);
            match result {
                Ok(_) => app.toast_ok(if approve {
                    "Action approved"
                } else {
                    "Request dismissed"
                }),
                Err(err) => {
                    let message = err.message();
                    app.toast_err(message.clone());
                    error.set(Some(message));
                }
            }
        });
    };
    view! {
        <article class="assistant-review">
            <h4>{label}</h4>
            {summary}
            <p class="assistant-expiry">{format!("{client} · Expires at {expires}")}</p>
            <div class="assistant-row">
                <button type="button" class="btn primary sm" disabled=move || busy.get()
                    on:click=move |_| submit(true)>{label}</button>
                <button type="button" class="btn ghost sm" disabled=move || busy.get()
                    on:click=move |_| submit(false)>"Dismiss"</button>
            </div>
        </article>
    }
}

fn mail_preview(mail: AssistantMail, send_at: Option<i64>) -> impl IntoView {
    let app = app();
    let sender = move || {
        app.accounts.with(|accounts| {
            accounts
                .iter()
                .find(|account| account.id == mail.account_id)
                .map(|account| account.email.clone())
                .unwrap_or_else(|| "Mailbox unavailable".into())
        })
    };
    view! {
        <dl class="assistant-mail">
            <dt>"From"</dt><dd>{sender}</dd>
            <dt>"To"</dt><dd>{mail.to.join(", ")}</dd>
            <dt>"Subject"</dt><dd>{mail.subject}</dd>
            {send_at.map(|time| view! {
                <dt>"When"</dt><dd>{format!("{} at {} (local time)", js::fmt_date(time as f64, true), js::fmt_time(time as f64))}</dd>
            })}
        </dl>
        <p class="assistant-message">{mail.text}</p>
    }
}

fn client_config(provider: &str, key: &Credential) -> (&'static str, String) {
    let url = &key.endpoint;
    let token = &key.token;
    let authorization = format!("Bearer {token}");
    match provider {
        "codex" => ("Add to your Codex config.toml", format!(
            "[mcp_servers.wireshock]\nurl = {url:?}\nhttp_headers = {{ Authorization = {authorization:?} }}"
        )),
        "grok-build" => ("Add to your Grok Build config.toml", format!(
            "[mcp_servers.wireshock]\nurl = {url:?}\nheaders = {{ Authorization = {authorization:?} }}"
        )),
        "google-adk" => ("Add to your ADK agent’s Python file", format!(
            "from google.adk.tools.mcp_tool import McpToolset\nfrom google.adk.tools.mcp_tool.mcp_session_manager import StreamableHTTPConnectionParams\n\nwireshock = McpToolset(connection_params=StreamableHTTPConnectionParams(\n    url={url:?},\n    headers={{\"Authorization\": {authorization:?}}},\n))\n# Include wireshock in your agent’s tools list."
        )),
        "antigravity" => ("Merge into Antigravity’s mcp_config.json", json_config(json!({
            "serverUrl": url, "headers": { "Authorization": authorization }
        }))),
        "cursor" => ("Merge into your Cursor user mcp.json", json_config(json!({
            "url": url, "headers": { "Authorization": authorization }
        }))),
        _ => ("Save as a private MCP config and launch Claude Code with --mcp-config", json_config(json!({
            "type": "http", "url": url, "headers": { "Authorization": authorization }
        }))),
    }
}

fn json_config(config: Value) -> String {
    serde_json::to_string_pretty(&json!({ "mcpServers": { "wireshock": config } }))
        .unwrap_or_default()
}
