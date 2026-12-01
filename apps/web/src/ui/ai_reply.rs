use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;
use wireshock_types::{
    GenerateReply, GeneratedReply, MessageId, ReplyModel, ReplyProvider, SaveReplyProvider,
};

use super::assistant::AssistantOpen;
use super::reader::reply_init;
use crate::router::Route;
use crate::state::{app, ComposeMode};
use crate::{api, sync};

const PROVIDER_PATH: &str = "/api/assistant/reply-provider";
const PRESETS: &[(&str, &str)] = &[
    ("OpenRouter", "https://openrouter.ai/api/v1"),
    ("OpenCode", "https://opencode.ai/inference/openai/v1"),
    ("OpenAI", "https://api.openai.com/v1"),
    ("Groq", "https://api.groq.com/openai/v1"),
    ("Mistral", "https://api.mistral.ai/v1"),
    ("DeepSeek", "https://api.deepseek.com/v1"),
    ("xAI", "https://api.x.ai/v1"),
    ("Custom", ""),
];

#[derive(Clone, Copy)]
pub(super) struct ReplyTarget(pub RwSignal<Option<(MessageId, MessageId)>>);

#[derive(Clone, Copy)]
pub(super) struct ReplyModelChoice(pub RwSignal<Option<(String, String)>>);

fn selected_model(provider: &ReplyProvider, choice: Option<(String, String)>) -> String {
    choice
        .filter(|(endpoint, _)| endpoint == &provider.endpoint)
        .map(|(_, model)| model)
        .unwrap_or_else(|| provider.model.clone())
}

type ModelDiscovery = Option<Result<Vec<ReplyModel>, api::ApiErr>>;

#[component]
pub(super) fn AiReply() -> impl IntoView {
    let app = app();
    let open = expect_context::<AssistantOpen>().0;
    let target = expect_context::<ReplyTarget>().0;
    let choice = expect_context::<ReplyModelChoice>().0;
    let model_refresh = RwSignal::new(0);
    let refresh = RwSignal::new(0);
    let status = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let config = LocalResource::new(move || {
        refresh.track();
        api::get::<Option<ReplyProvider>>(PROVIDER_PATH)
    });
    let catalog = LocalResource::new(move || {
        model_refresh.track();
        let provider = config.get();
        async move {
            let provider = provider?.ok()??;
            let path = format!(
                "{PROVIDER_PATH}/models?endpoint={}",
                api::enc(&provider.endpoint)
            );
            Some(api::get::<Vec<ReplyModel>>(&path).await)
        }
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
        let model = selected_model(&provider, choice.get_untracked())
            .trim()
            .to_string();
        if model.is_empty() {
            return;
        }
        status.set(None);
        busy.set(true);
        spawn_local(async move {
            let response = api::post::<_, GeneratedReply>(
                "/api/assistant/generate-reply",
                &GenerateReply {
                    message_id,
                    endpoint: provider.endpoint,
                    model: Some(model),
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
                    let session_provider = saved.clone();
                    let generation = move || session_provider.clone()
                        .map(|provider| {
                            let host = provider.endpoint.strip_prefix("https://").unwrap_or(&provider.endpoint)
                                .split('/').next().unwrap_or_default();
                            let destination = format!("Recent thread text will be shared with {host} to generate this draft.");
                            let provider = StoredValue::new(provider);
                            let model = Signal::derive(move || provider.with_value(|provider| selected_model(provider, choice.get())));
                            let choose = Callback::new(move |value| {
                                choice.set(Some((provider.with_value(|provider| provider.endpoint.clone()), value)));
                            });
                            view! {
                                <ModelPicker catalog refresh=model_refresh model choose busy />
                                <Show when=move || active_thread().is_some()>
                                <p>{destination.clone()}</p>
                                <button type="button" class="btn primary sm"
                                    disabled=move || busy.get() || model.get().trim().is_empty() on:click=generate>
                                    {move || if busy.get() { "Generating…" } else { "Generate reply" }}
                                </button>
                                </Show>
                            }
                        });
                    view! {
                        {generation}
                        <Show when=move || configured && active_thread().is_none()>
                            <p>"Open an email thread to generate a reply."</p>
                        </Show>
                        <details class="ai-provider" open=!configured>
                            <summary>{if configured { "Reply provider settings" } else { "Set up a reply provider" }}</summary>
                            <ProviderForm saved refresh disabled=busy choice />
                        </details>
                    }.into_any()
                }
            }}
            {move || status.get().map(|message| view! { <p class="assistant-error" role="alert">{message}</p> })}
        </section>
    }
}

#[component]
fn ModelPicker(
    catalog: LocalResource<ModelDiscovery>,
    refresh: RwSignal<i32>,
    model: Signal<String>,
    choose: Callback<String>,
    busy: RwSignal<bool>,
) -> impl IntoView {
    view! {
        <div class="ai-model-picker">
            <div class="assistant-row">
                <label for="ai-reply-model">"Model"</label>
                <button type="button" class="icon-btn" title="Refresh models" aria-label="Refresh models"
                    disabled=move || busy.get()
                    on:click=move |_| refresh.update(|n| *n += 1)>{super::icon("refresh")}</button>
            </div>
            {move || match catalog.get().flatten() {
                Some(Ok(options)) if !options.is_empty() => view! {
                    <ModelOptions options model choose busy />
                }.into_any(),
                result => {
                    let text = match result {
                        None => "Loading models…".to_string(),
                        Some(Ok(_)) => "Your provider returned no compatible models. Enter a model ID.".into(),
                        Some(Err(err)) => format!("{} Enter a model ID or refresh the list.", err.message()),
                    };
                    view! {
                        <p role="status">{text}</p>
                        <input id="ai-reply-model" type="text" maxlength="200" autocomplete="off" spellcheck="false"
                            placeholder="Model ID" disabled=move || busy.get()
                            prop:value=move || model.get()
                            on:input=move |ev| choose.run(event_target_value(&ev))/>
                    }.into_any()
                }
            }}
        </div>
    }
}

#[component]
fn ModelOptions(
    options: Vec<ReplyModel>,
    model: Signal<String>,
    choose: Callback<String>,
    busy: RwSignal<bool>,
) -> impl IntoView {
    let searchable = options.len() > 12;
    let options = StoredValue::new(options);
    let query = RwSignal::new(String::new());
    view! {
        {searchable.then(|| view! {
            <input class="ai-model-search" type="search" aria-label="Filter models" placeholder="Filter models"
                autocomplete="off" spellcheck="false" disabled=move || busy.get()
                on:input=move |ev| query.set(event_target_value(&ev).trim().to_lowercase()) />
        })}
        <select id="ai-reply-model" disabled=move || busy.get()
            on:change=move |ev| choose.run(event_target_value(&ev))>
            <option value="" disabled prop:selected=move || model.get().is_empty()>"Choose a model"</option>
            {move || {
                let current = model.get();
                let q = query.get();
                options.with_value(|all| {
                    let custom = (!current.is_empty() && !all.iter().any(|option| option.id == current))
                        .then(|| view! { <option value=current.clone() selected>{current.clone()}</option> });
                    let visible = all.iter().filter(|option| option.id == current || q.is_empty()
                        || option.id.to_lowercase().contains(&q)
                        || option.name.as_ref().is_some_and(|name| name.to_lowercase().contains(&q)))
                        .map(|option| {
                            let id = option.id.clone();
                            let selected = id == current;
                            let label = option.name.as_ref().filter(|name| **name != id)
                                .map(|name| format!("{name} · {id}"))
                                .unwrap_or_else(|| id.clone());
                            view! { <option value=id selected=selected>{label}</option> }
                        }).collect_view();
                    (custom, visible)
                })
            }}
        </select>
    }
}

#[component]
fn ProviderForm(
    saved: Option<ReplyProvider>,
    refresh: RwSignal<i32>,
    disabled: RwSignal<bool>,
    choice: RwSignal<Option<(String, String)>>,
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
                        choice.set(None);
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
            <label for="ai-model">"Default model ID (optional)"</label>
            <input id="ai-model" maxlength="200" autocomplete="off" spellcheck="false"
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
                                Ok(_) => { choice.set(None); refresh.update(|n| *n += 1); },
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
