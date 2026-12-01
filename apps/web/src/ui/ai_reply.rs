use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;
use wireshock_types::{GenerateReply, GeneratedReply, MessageId, ReplyProvider, SaveReplyProvider};

use super::assistant::AssistantOpen;
use super::reader::reply_init;
use crate::router::Route;
use crate::state::{app, ComposeMode};
use crate::{api, sync};

const PROVIDER_PATH: &str = "/api/assistant/reply-provider";
const PRESETS: &[(&str, &str)] = &[
    ("OpenRouter", "https://openrouter.ai/api/v1"),
    ("OpenCode Zen", "https://opencode.ai/zen/v1"),
    ("OpenAI", "https://api.openai.com/v1"),
    ("Groq", "https://api.groq.com/openai/v1"),
    ("Mistral", "https://api.mistral.ai/v1"),
    ("DeepSeek", "https://api.deepseek.com/v1"),
    ("xAI", "https://api.x.ai/v1"),
    ("Custom", ""),
];

#[derive(Clone, Copy)]
pub(super) struct ReplyTarget(pub RwSignal<Option<(MessageId, MessageId)>>);

#[component]
pub(super) fn AiReply() -> impl IntoView {
    let app = app();
    let open = expect_context::<AssistantOpen>().0;
    let target = expect_context::<ReplyTarget>().0;
    let refresh = RwSignal::new(0);
    let status = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let config = LocalResource::new(move || {
        refresh.track();
        api::get::<Option<ReplyProvider>>(PROVIDER_PATH)
    });
    let active_thread = move || {
        let Route::Mail {
            open: Some(current),
            ..
        } = app.route.get()
        else {
            return None;
        };
        target.get().filter(|(route, _)| *route == current)
    };
    let generate = move |_| {
        let Some((current, message_id)) = active_thread() else {
            return;
        };
        if app.compose.get_untracked().is_some() {
            status.set(Some(
                "Close or save your current draft before generating a reply.".into(),
            ));
            return;
        }
        let Some(provider) = config.get_untracked().and_then(Result::ok).flatten() else {
            return;
        };
        status.set(None);
        busy.set(true);
        spawn_local(async move {
            let response = api::post::<_, GeneratedReply>(
                "/api/assistant/generate-reply",
                &GenerateReply {
                    message_id,
                    endpoint: provider.endpoint,
                },
            )
            .await;
            let text = match response {
                Ok(reply) => reply.text,
                Err(err) => {
                    if busy.try_set(false).is_none() {
                        status.set(Some(err.message()));
                    }
                    return;
                }
            };
            let draft = reply_init(app, ComposeMode::Reply, message_id).await;
            if busy.try_set(false).is_some() {
                return;
            }
            if !matches!(app.route.get_untracked(), Route::Mail { open: Some(id), .. } if id == current)
                || app.compose.get_untracked().is_some()
            {
                status.set(Some(
                    "Return to the thread with no draft open and try again.".into(),
                ));
                return;
            }
            let Some(mut draft) = draft else {
                status.set(Some("The reply target is no longer available.".into()));
                return;
            };
            draft.html = sync::html_escape(&text).replace('\n', "<br>");
            app.open_compose(draft);
            open.set(false);
        });
    };

    view! {
        <section class="assistant-section" aria-labelledby="ai-reply-title">
            <h3 id="ai-reply-title">"Draft a reply"</h3>
            {move || match config.get() {
                None => view! { <p role="status">"Loading reply provider…"</p> }.into_any(),
                Some(Err(err)) => view! {
                    <p role="alert">{err.message()}</p>
                    <button type="button" class="btn sm" on:click=move |_| refresh.update(|n| *n += 1)>"Retry"</button>
                }.into_any(),
                Some(Ok(saved)) => {
                    let configured = saved.is_some();
                    let destination = saved.as_ref().map(|p| {
                        let host = p.endpoint.strip_prefix("https://").unwrap_or(&p.endpoint)
                            .split('/').next().unwrap_or_default();
                        format!("Recent thread text will be shared with {host} to generate this draft.")
                    }).unwrap_or_default();
                    view! {
                        <Show when=move || configured && active_thread().is_some()>
                            <p>{destination.clone()}</p>
                            <button type="button" class="btn primary sm" disabled=move || busy.get() on:click=generate>
                                {move || if busy.get() { "Generating…" } else { "Generate reply" }}
                            </button>
                        </Show>
                        <Show when=move || configured && active_thread().is_none()>
                            <p>"Open an email thread to generate a reply."</p>
                        </Show>
                        <details class="ai-provider" open=!configured>
                            <summary>{if configured { "Reply provider settings" } else { "Set up a reply provider" }}</summary>
                            <ProviderForm saved refresh disabled=busy />
                        </details>
                    }.into_any()
                }
            }}
            {move || status.get().map(|message| view! { <p class="assistant-error" role="alert">{message}</p> })}
        </section>
    }
}

#[component]
fn ProviderForm(
    saved: Option<ReplyProvider>,
    refresh: RwSignal<i32>,
    disabled: RwSignal<bool>,
) -> impl IntoView {
    let app = app();
    let endpoint = RwSignal::new(
        saved
            .as_ref()
            .map(|p| p.endpoint.clone())
            .unwrap_or_default(),
    );
    let model = RwSignal::new(saved.as_ref().map(|p| p.model.clone()).unwrap_or_default());
    let key = RwSignal::new(String::new());
    let saving = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let locked = move || saving.get() || disabled.get();
    let saved_endpoint = StoredValue::new(
        saved
            .as_ref()
            .filter(|p| p.has_key)
            .map(|p| p.endpoint.clone()),
    );
    let has_key = move || {
        saved_endpoint.get_value().is_some_and(|saved| {
            let value = endpoint.get();
            saved
                .trim_end_matches("/chat/completions")
                .trim_end_matches('/')
                == value
                    .trim_end_matches("/chat/completions")
                    .trim_end_matches('/')
                || saved == value
        })
    };
    view! {
        <form class="ai-provider-form" on:submit=move |ev| {
            ev.prevent_default();
            if locked() { return; }
            saving.set(true);
            error.set(None);
            let value = key.get_untracked();
            let input = SaveReplyProvider {
                endpoint: endpoint.get_untracked(),
                model: model.get_untracked(),
                api_key: (!value.is_empty()).then_some(value),
            };
            spawn_local(async move {
                let result = api::send::<_, ReplyProvider>("PUT", PROVIDER_PATH, &input).await;
                if saving.try_set(false).is_some() { return; }
                match result {
                    Ok(_) => {
                        app.toast_ok("Reply provider saved");
                        refresh.update(|n| *n += 1);
                    }
                    Err(err) => error.set(Some(err.message())),
                }
            });
        }>
            <label for="ai-preset">"Provider preset"</label>
            <select id="ai-preset" disabled=locked on:change=move |ev| {
                endpoint.set(event_target_value(&ev));
                key.set(String::new());
            }>
                <option value="" selected>"Choose a preset"</option>
                {PRESETS.iter().map(|(name, url)| view! { <option value=*url>{*name}</option> }).collect_view()}
            </select>
            <label for="ai-endpoint">"API endpoint"</label>
            <input id="ai-endpoint" type="url" required maxlength="2048" autocomplete="off" spellcheck="false"
                placeholder="https://provider.example/v1" prop:value=move || endpoint.get()
                disabled=locked on:input=move |ev| endpoint.set(event_target_value(&ev)) />
            <label for="ai-model">"Model ID"</label>
            <input id="ai-model" required maxlength="200" autocomplete="off" spellcheck="false"
                prop:value=move || model.get() disabled=locked on:input=move |ev| model.set(event_target_value(&ev)) />
            <label for="ai-api-key">"API key"</label>
            <input id="ai-api-key" type="password" maxlength="4096" autocomplete="new-password"
                placeholder=move || if has_key() { "Saved · enter to replace" } else { "Optional for endpoints without a key" }
                prop:value=move || key.get() disabled=locked on:input=move |ev| key.set(event_target_value(&ev)) />
            <div class="assistant-row">
                <button class="btn primary sm" type="submit" disabled=locked>
                    {move || if saving.get() { "Saving…" } else { "Save provider" }}
                </button>
                {saved.is_some().then(|| view! {
                    <button class="btn ghost sm" type="button" disabled=locked on:click=move |_| {
                        saving.set(true);
                        error.set(None);
                        spawn_local(async move {
                            let result = api::delete::<wireshock_types::OkResponse>(PROVIDER_PATH).await;
                            if saving.try_set(false).is_some() { return; }
                            match result {
                                Ok(_) => refresh.update(|n| *n += 1),
                                Err(err) => error.set(Some(err.message())),
                            }
                        });
                    }>"Remove provider"</button>
                })}
            </div>
            {move || error.get().map(|message| view! { <p class="assistant-error" role="alert">{message}</p> })}
        </form>
    }
}
